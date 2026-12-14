use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};

use axum::{
    extract::{ConnectInfo, OriginalUri, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{api::ApiError, db::Db};

pub const ANONYMOUS_USER_ID: i64 = 0;

#[derive(Clone)]
pub struct Access {
    pub db: Db,
    trusted_proxy: Option<IpAddr>,
    slots: Arc<Mutex<HashMap<Actor, usize>>>,
}

#[derive(Clone)]
pub struct Credential {
    pub id: i64,
    pub user_id: i64,
    pub allow_ai: bool,
    pub allow_write: bool,
    digest: String,
}

#[derive(Clone)]
pub struct Caller {
    pub credential: Option<Credential>,
    pub ip: IpAddr,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Actor {
    Anonymous(IpAddr),
    User(i64),
}

pub struct Slot {
    actor: Actor,
    slots: Arc<Mutex<HashMap<Actor, usize>>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut usage = self.slots.lock().expect("request slots lock");
        if let Some(count) = usage.get_mut(&self.actor) {
            *count -= 1;
            if *count == 0 {
                usage.remove(&self.actor);
            }
        }
    }
}

pub fn random_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

impl Credential {
    fn anonymous_submitter() -> Self {
        Self {
            id: 0,
            user_id: ANONYMOUS_USER_ID,
            allow_ai: false,
            allow_write: true,
            digest: "system:anonymous".into(),
        }
    }

    fn require_write(self) -> Result<Self, ApiError> {
        if !self.allow_write {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "credential cannot report data",
            ));
        }
        Ok(self)
    }

    pub fn actor_key(&self) -> String {
        format!("account:{}", self.user_id)
    }

    pub fn ensure_active(&self, db: &Connection) -> Result<(), ApiError> {
        let exists: bool = db
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM credentials c JOIN users u ON u.id = c.user_id
             WHERE c.id = ?1 AND c.token_digest = ?2 AND c.revoked_at IS NULL AND u.blocked = 0)",
            )?
            .query_row(params![self.id, self.digest], |row| row.get(0))?;
        if exists { Ok(()) } else { Err(unauthorized()) }
    }

    pub fn record(
        &self,
        db: &Connection,
        kind: &str,
        uuid: &str,
        detail: &str,
    ) -> rusqlite::Result<()> {
        db.prepare_cached(
            "INSERT INTO credential_events (credential_id, kind, target_uuid, detail) VALUES (?1, ?2, ?3, ?4)",
        )?.execute(params![self.id, kind, uuid, detail])?;
        Ok(())
    }
}

impl Access {
    pub fn new(db: Db, trusted_proxy: Option<IpAddr>) -> Self {
        Self {
            db,
            trusted_proxy,
            slots: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn allow_query(&self, caller: &Caller, max: usize) -> Result<Slot, ApiError> {
        let actor = caller
            .credential
            .as_ref()
            .map_or(Actor::Anonymous(caller.ip), |c| Actor::User(c.user_id));
        let mut usage = self.slots.lock().expect("request slots lock");
        if max == 0 || usage.get(&actor).copied().unwrap_or(0) >= max {
            return Err(limited());
        }
        if matches!(actor, Actor::Anonymous(_))
            && usage
                .keys()
                .filter(|key| matches!(key, Actor::Anonymous(_)))
                .count()
                >= 32
        {
            return Err(limited());
        }
        if usage.values().sum::<usize>() >= 128 {
            return Err(limited());
        }
        *usage.entry(actor).or_default() += 1;
        Ok(Slot {
            actor,
            slots: self.slots.clone(),
        })
    }

    pub async fn credential(
        &self,
        caller: &Caller,
        client_user_id: &str,
    ) -> Result<Option<Credential>, ApiError> {
        if !client_user_id.starts_with("sb_") {
            return Ok(caller.credential.clone());
        }
        if let Some(existing) = &caller.credential {
            if existing.digest != digest(client_user_id) {
                return Err(ApiError(StatusCode::FORBIDDEN, "credential mismatch"));
            }
            return Ok(Some(existing.clone()));
        }
        self.resolve(client_user_id).await.map(Some)
    }

    pub async fn writer(
        &self,
        caller: &Caller,
        client_user_id: &str,
    ) -> Result<Credential, ApiError> {
        self.credential(caller, client_user_id)
            .await?
            .ok_or_else(unauthorized)?
            .require_write()
    }

    pub async fn submitter(
        &self,
        caller: &Caller,
        client_user_id: &str,
    ) -> Result<Credential, ApiError> {
        self.credential(caller, client_user_id)
            .await?
            .unwrap_or_else(Credential::anonymous_submitter)
            .require_write()
    }

    async fn resolve(&self, token: &str) -> Result<Credential, ApiError> {
        if !token.strip_prefix("sb_").is_some_and(|secret| {
            secret.len() == 64 && secret.bytes().all(|b| b.is_ascii_hexdigit())
        }) {
            return Err(unauthorized());
        }
        let digest = digest(token);
        self.db.read(move |db| {
            db.prepare_cached(
                "SELECT c.id, c.user_id, c.allow_ai, c.allow_write FROM credentials c JOIN users u ON u.id = c.user_id
                 WHERE c.token_digest = ?1 AND c.revoked_at IS NULL AND u.blocked = 0 AND u.id <> 0",
            )?.query_row([&digest], |row| Ok(Credential {
                id: row.get(0)?, user_id: row.get(1)?, allow_ai: row.get(2)?, allow_write: row.get(3)?, digest: digest.clone(),
            })).optional()?.ok_or_else(unauthorized)
        }).await
    }

    pub(crate) fn peer_ip(&self, request: &Request) -> IpAddr {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        if peer.is_some()
            && peer == self.trusted_proxy
            && let Some(ip) = request
                .headers()
                .get("x-forwarded-for")
                .and_then(|value| value.to_str().ok())
                .and_then(|chain| chain.rsplit(',').next())
                .and_then(|ip| ip.trim().parse().ok())
        {
            return ip;
        }
        peer.unwrap_or(IpAddr::from([0, 0, 0, 0]))
    }
}

pub async fn authenticate(
    State(access): State<Access>,
    mut request: Request,
    next: Next,
) -> Response {
    let token = request_token(&request).map(|token| token.map(str::to_owned));
    let credential = match token {
        Ok(Some(token)) => access.resolve(&token).await.map(Some),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    let mut response = match credential {
        Ok(credential) => {
            let ip = access.peer_ip(&request);
            request.extensions_mut().insert(Caller { credential, ip });
            next.run(request).await
        }
        Err(error) => error.into_response(),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if response.status() == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

fn request_token(request: &Request) -> Result<Option<&str>, ApiError> {
    let path = request
        .extensions()
        .get::<OriginalUri>()
        .map_or_else(|| request.uri().path(), |uri| uri.0.path());
    let path_token = path
        .strip_prefix("/t/")
        .and_then(|path| path.split('/').next());
    let header = bearer(request.headers())?;
    if let (Some(a), Some(b)) = (path_token, header)
        && a != b
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "credential mismatch"));
    }
    Ok(path_token.or(header))
}

fn bearer(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    let Some(header) = headers.get(header::AUTHORIZATION) else {
        return Ok(None);
    };
    let value = header.to_str().map_err(|_| unauthorized())?;
    let (scheme, token) = value.split_once(' ').ok_or_else(unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(unauthorized());
    }
    Ok(Some(token))
}

pub fn unauthorized() -> ApiError {
    ApiError(
        StatusCode::UNAUTHORIZED,
        "a valid service credential is required",
    )
}

pub fn limited() -> ApiError {
    ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "account concurrency limit reached",
    )
}
