use std::{fmt, sync::Arc, time::Instant};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Query, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    access::{self, ANONYMOUS_USER_ID, Access, Caller, Credential, Slot},
    admin,
    analysis::{Analysis, json_response, worker::Worker},
    cache::ResultCache,
    db::Db,
    model::{Action, Category, Segment, VideoPart},
    policy,
    segments::{self, EMPTY},
    web,
};

#[derive(Clone)]
struct AppState {
    db: Db,
    policy: policy::Engine,
    cache: Arc<ResultCache>,
    analysis: Analysis,
    access: Access,
    started: Instant,
}

pub fn router(
    db: Db,
    cache: ResultCache,
    worker: Option<Worker>,
    access: Access,
    web_config: web::Config,
    admin_config: admin::Config,
    feedback: obsb_training_feedback::Store,
) -> Router {
    let cache = Arc::new(cache);
    let policy = policy::Engine::new(db.clone());
    let inference_enabled = worker.is_some();
    let analysis = Analysis::new(db.clone(), cache.clone(), worker, policy.clone());
    let state = AppState {
        db: db.clone(),
        policy: policy.clone(),
        cache: cache.clone(),
        analysis: analysis.clone(),
        access: access.clone(),
        started: Instant::now(),
    };
    let sponsor = Router::new()
        .route("/api/status/uptime", get(uptime))
        .route("/api/userInfo", get(user_info))
        .route(
            "/api/skipSegments",
            get(list_segments).post(submit_segments),
        )
        .route("/api/voteOnSponsorTime", post(vote))
        .route("/api/viewedVideoSponsorTime", post(viewed))
        .route_layer(axum::middleware::from_fn_with_state(
            access.clone(),
            access::authenticate,
        ))
        .with_state(state.clone());
    Router::new()
        .route("/dashboard/queue", get(dashboard_queue))
        .with_state(state)
        .merge(sponsor.clone())
        .nest("/t/{token}", sponsor)
        .merge(admin::router(
            db.clone(),
            access,
            admin_config,
            web_config.clone(),
            cache,
            analysis,
            feedback,
        ))
        .merge(web::router(db, web_config, policy, inference_enabled))
}

async fn dashboard_queue(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(state.analysis.queue_snapshot().await?),
    ))
}

#[derive(Debug)]
pub struct ApiError(pub(crate) StatusCode, pub(crate) &'static str);

impl ApiError {
    fn bad_request(message: &'static str) -> Self {
        Self(StatusCode::BAD_REQUEST, message)
    }

    fn not_found() -> Self {
        Self(StatusCode::NOT_FOUND, "segment not found")
    }

    pub fn unavailable() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "database busy, please retry",
        )
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        eprintln!("internal error: {error}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.0, self.1)
    }
}

impl std::error::Error for ApiError {}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                Self::unavailable()
            }
            _ => Self::internal(error),
        }
    }
}

async fn uptime(State(state): State<AppState>) -> String {
    state.started.elapsed().as_secs().to_string()
}

#[derive(Deserialize)]
struct UserQuery {
    #[serde(rename = "userID")]
    user_id: String,
    values: String,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct UserInfo {
    segment_count: i64,
    view_count: i64,
    minutes_saved: f64,
}

async fn user_info(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<UserQuery>,
) -> Result<Json<UserInfo>, ApiError> {
    serde_json::from_str::<Vec<String>>(&query.values)
        .map_err(|_| ApiError::bad_request("values must be a JSON array of strings"))?;
    let Some(credential) = state.access.credential(&caller, &query.user_id).await? else {
        return Ok(Json(UserInfo::default()));
    };
    let _slot = state.access.allow_query(
        &Caller {
            credential: Some(credential.clone()),
            ip: caller.ip,
        },
        state
            .policy
            .resolve(credential.user_id, None)
            .await?
            .parallel,
    )?;
    let user_key = credential.actor_key();
    let info = state
        .db
        .read(move |connection| {
            credential.ensure_active(connection)?;
            // SponsorBlock caps the rewarded time of each segment at 600 seconds.
            Ok(connection.query_row(
                "SELECT COUNT(*), COALESCE(SUM(views), 0),
                        COALESCE(SUM(MIN(end_time - start_time, 600.0) * views) / 60.0, 0.0)
                 FROM segments
                 WHERE user_key = ?1 AND hidden = 0 AND shadow_hidden = 0 AND votes > -2",
                [user_key],
                |row| {
                    Ok(UserInfo {
                        segment_count: row.get(0)?,
                        view_count: row.get(1)?,
                        minutes_saved: row.get(2)?,
                    })
                },
            )?)
        })
        .await?;
    Ok(Json(info))
}

async fn list_segments(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(part): Query<VideoPart>,
) -> Result<Response, ApiError> {
    validate_part(&part)?;
    let account = if let Some(credential) = caller.credential.clone() {
        let rules = state.policy.resolve(credential.user_id, None).await?;
        Some((credential, rules))
    } else {
        None
    };
    let slot = state.access.allow_query(
        &caller,
        account.as_ref().map_or(1, |(_, rules)| rules.parallel),
    )?;
    let admission = if let Some((credential, rules)) = account {
        let user = credential.user_id;
        if rules.mask(user, &part) {
            return Ok(json_response(Body::from(EMPTY)));
        }
        let key = part.clone();
        if let Some(body) = state
            .db
            .read(move |db| {
                let tx = db.unchecked_transaction()?;
                segments::personalized(&tx, &key, user)
            })
            .await?
        {
            return Ok(json_response(Body::from(body)));
        }
        (credential.allow_ai && rules.pending > 0 && rules.daily_jobs > 0)
            .then_some((credential, rules))
    } else {
        None
    };
    let response = state.analysis.query(part, admission).await?;
    if response.headers().contains_key("x-accel-buffering") {
        let (parts, body) = response.into_parts();
        let stream = body.into_data_stream().map(move |chunk| {
            let _guard = &slot;
            chunk
        });
        return Ok(Response::from_parts(parts, Body::from_stream(stream)));
    }
    Ok(response)
}

async fn write_access(
    state: &AppState,
    caller: &Caller,
    token: &str,
) -> Result<(Credential, Slot), ApiError> {
    let credential = state.access.writer(caller, token).await?;
    let slot = write_slot(state, caller, &credential).await?;
    Ok((credential, slot))
}

async fn write_slot(
    state: &AppState,
    caller: &Caller,
    credential: &Credential,
) -> Result<Slot, ApiError> {
    let rules = state.policy.resolve(credential.user_id, None).await?;
    let anonymous = credential.user_id == ANONYMOUS_USER_ID;
    state.access.allow_query(
        &Caller {
            credential: (!anonymous).then(|| credential.clone()),
            ip: caller.ip,
        },
        if anonymous {
            rules.parallel.min(1)
        } else {
            rules.parallel
        },
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Submission {
    #[serde(flatten)]
    part: VideoPart,
    #[serde(rename = "userID", default)]
    user_id: String,
    #[serde(rename = "userAgent")]
    _user_agent: String,
    video_duration: f64,
    segments: Vec<NewSegment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewSegment {
    segment: [f64; 2],
    category: Category,
    action_type: Action,
}

async fn submit_segments(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    body: Result<Json<Submission>, JsonRejection>,
) -> Result<Json<Vec<Segment>>, ApiError> {
    let Submission {
        part,
        user_id,
        video_duration,
        segments,
        ..
    } = json_body(body)?;
    validate_part(&part)?;
    if !video_duration.is_finite() || video_duration <= 0.0 || segments.is_empty() {
        return Err(ApiError::bad_request(
            "positive videoDuration and segments required",
        ));
    }
    for entry in &segments {
        if !entry.category.supports(entry.action_type.name())
            || !entry
                .action_type
                .valid_interval(entry.segment, video_duration)
        {
            return Err(ApiError::bad_request(
                "invalid segment for category, action or duration",
            ));
        }
    }
    let credential = state.access.submitter(&caller, &user_id).await?;
    let _slot = write_slot(&state, &caller, &credential).await?;
    let user_key = credential.actor_key();
    let cache = state.cache.clone();
    let result = state
        .db
        .write(move |connection| {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            credential.ensure_active(&transaction)?;
            let rules = state.policy.current(&transaction, credential.user_id, None)?;
            if !rules.submit {
                return Err(ApiError(StatusCode::FORBIDDEN, "account policy disallows submissions"));
            }
            let mut result = Vec::with_capacity(segments.len());
            {
                let mut insert = transaction.prepare_cached(
                    "INSERT INTO segments
                         (uuid, video_id, cid, start_time, end_time, video_duration,
                          original_category, category, action_type, user_key, hidden)
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10
                     WHERE NOT EXISTS (
                         SELECT 1 FROM segments s
                         WHERE video_id = ?2 AND cid = ?3 AND start_time = ?4 AND end_time = ?5
                           AND action_type = ?8 AND original_category = ?7
                           AND ((hidden = 0 AND shadow_hidden = 0 AND votes > -2)
                             OR (?10 AND user_key = ?9 AND NOT EXISTS (
                                 SELECT 1 FROM legacy_segment_attribution WHERE segment_uuid = s.uuid)))
                     )",
                )?;
                for entry in segments {
                    let uuid = Uuid::new_v4().simple().to_string();
                    let category = entry.category.name();
                    let action = entry.action_type.name();
                    let added = insert.execute(params![
                        uuid,
                        part.video_id,
                        part.cid,
                        entry.segment[0],
                        entry.segment[1],
                        video_duration,
                        category,
                        action,
                        user_key,
                        rules.review,
                    ])?;
                    if added == 0 {
                        return Err(ApiError(StatusCode::CONFLICT, "segment already exists"));
                    }
                    transaction.execute(
                        "INSERT INTO credential_segments (segment_uuid, credential_id, review_state) VALUES (?1, ?2, ?3)",
                        params![uuid, credential.id, if rules.review { "pending" } else { "published" }],
                    )?;
                    credential.record(&transaction, "submit", &uuid, "")?;
                    result.push(Segment {
                        cid: part.cid.clone(),
                        uuid,
                        segment: entry.segment,
                        category: category.into(),
                        action_type: action.into(),
                        video_duration,
                        votes: 0,
                        locked: 0,
                        source: "human",
                    });
                }
            }
            if !rules.review {
                let human_ids: Vec<_> = result.iter().map(|segment| segment.uuid.as_str()).collect();
                obsb_training_feedback::probe::replacement(
                    &transaction, &part.video_id, &part.cid, &human_ids,
                    obsb_training_feedback::probe::Author::Credential(credential.id), None,
                )?;
                transaction.execute("DELETE FROM ai_segments WHERE video_id = ?1 AND cid = ?2", params![part.video_id, part.cid])?;
            }
            transaction.commit()?;
            if !rules.review { cache.invalidate(&part); }
            Ok(result)
        })
        .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
struct VoteQuery {
    #[serde(rename = "UUID")]
    uuid: String,
    #[serde(rename = "userID")]
    user_id: String,
    #[serde(rename = "type")]
    vote_type: Option<u8>,
    category: Option<Category>,
}

enum Vote {
    Rating(i64),
    Category(Category),
}

async fn vote(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<VoteQuery>,
) -> Result<StatusCode, ApiError> {
    validate_uuid(&query.uuid)?;
    let vote = match (query.vote_type, query.category) {
        (Some(0), None) => Vote::Rating(-1),
        (Some(1), None) => Vote::Rating(1),
        (None, Some(category)) => Vote::Category(category),
        _ => return Err(ApiError::bad_request("expected type=0/1 or category")),
    };
    let (credential, _slot) = write_access(&state, &caller, &query.user_id).await?;
    let user_key = credential.actor_key();
    let cache = state.cache.clone();
    state
        .db
        .write(move |connection| {
            let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            credential.ensure_active(&transaction)?;
            let rules = state.policy.current(&transaction, credential.user_id, None)?;
            let uuid = query.uuid;
            let (part, ai, locked, action, original): (VideoPart, bool, bool, String, String) = transaction
                .query_row(
                    "SELECT video_id, cid, 0, locked, action_type, original_category FROM segments s WHERE uuid = ?1
                      AND NOT EXISTS (SELECT 1 FROM credential_segments cs WHERE cs.segment_uuid = s.uuid AND cs.review_state IN ('pending', 'rejected'))
                     UNION ALL
                     SELECT video_id, cid, 1, 0, 'skip', COALESCE((
                         SELECT category FROM ai_category_baselines WHERE segment_uuid = ai_segments.uuid
                     ), 'sponsor') FROM ai_segments WHERE uuid = ?1
                     LIMIT 1",
                    [&uuid],
                    |row| Ok((
                        VideoPart { video_id: row.get(0)?, cid: row.get(1)? },
                        row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?,
                    )),
                )
                .optional()?
                .ok_or_else(ApiError::not_found)?;
            if locked {
                return Err(ApiError(StatusCode::FORBIDDEN, "segment is locked"));
            }
            if let Vote::Category(ref category) = vote && !category.supports(&action) {
                return Err(ApiError::bad_request("category does not support segment action"));
            }
            let detail = match &vote { Vote::Rating(value) => value.to_string(), Vote::Category(category) => category.name().into() };
            if ai && matches!(&vote, Vote::Rating(-1)) {
                let status = if rules.review {
                    obsb_training_feedback::Status::Quarantined
                } else {
                    obsb_training_feedback::Status::Applied
                };
                obsb_training_feedback::probe::downvote(&transaction, &part.video_id, &part.cid, &uuid, credential.id, status)?;
            }
            if rules.review {
                credential.record(&transaction, "vote_quarantined", &uuid, &detail)?;
                transaction.commit()?;
                return Ok(());
            }
            if ai && matches!(&vote, Vote::Rating(-1)) {
                transaction.execute("INSERT OR IGNORE INTO ai_user_rejections (user_id, segment_uuid) VALUES (?1, ?2)", params![credential.user_id, uuid])?;
                credential.record(&transaction, "vote", &uuid, &detail)?;
                transaction.commit()?;
                return Ok(());
            }
            let (segments_table, votes_table, categories_table) = if ai {
                ("ai_segments", "ai_segment_votes", "ai_category_votes")
            } else {
                ("segments", "segment_votes", "category_votes")
            };
            match vote {
                Vote::Rating(value) => {
                    let previous: i64 = transaction
                        .query_row(
                            &format!("SELECT value FROM {votes_table} WHERE segment_uuid = ?1 AND user_key = ?2"),
                            params![uuid, user_key],
                            |row| row.get(0),
                        )
                        .optional()?
                        .unwrap_or(0);
                    if previous != value {
                        transaction.execute(
                            &format!("INSERT INTO {votes_table} VALUES (?1, ?2, ?3)
                             ON CONFLICT (segment_uuid, user_key) DO UPDATE SET value = excluded.value"),
                            params![uuid, user_key, value],
                        )?;
                        transaction.execute(
                            &format!("UPDATE {segments_table} SET votes = votes + ?2 WHERE uuid = ?1"),
                            params![uuid, value - previous],
                        )?;
                    }
                }
                Vote::Category(category) => {
                    transaction.execute(
                        &format!("INSERT INTO {categories_table} VALUES (?1, ?2, ?3)
                         ON CONFLICT (segment_uuid, user_key) DO UPDATE SET category = excluded.category"),
                        params![uuid, user_key, category.name()],
                    )?;
                    transaction.execute(
                        &format!("WITH tallies AS (
                             SELECT category, COUNT(*) AS tally FROM {categories_table}
                             WHERE segment_uuid = ?1 GROUP BY category
                         )
                         UPDATE {segments_table} SET category = (
                             SELECT CASE WHEN COUNT(*) = 1 THEN MIN(category) ELSE ?2 END
                             FROM tallies WHERE tally = (SELECT MAX(tally) FROM tallies)
                         ) WHERE uuid = ?1"),
                        params![uuid, original],
                    )?;
                }
            }
            credential.record(&transaction, "vote", &uuid, &detail)?;
            transaction.commit()?;
            cache.invalidate(&part);
            Ok(())
        })
        .await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct ViewedSegment {
    #[serde(rename = "UUID")]
    uuid: String,
}

async fn viewed(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    body: Result<Json<ViewedSegment>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let ViewedSegment { uuid } = json_body(body)?;
    validate_uuid(&uuid)?;
    let (credential, _slot) = write_access(&state, &caller, "").await?;
    state
        .db
        .write(move |connection| {
            let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            credential.ensure_active(&transaction)?;
            let rules = state.policy.current(&transaction, credential.user_id, None)?;
            if rules.review {
                let exists: bool = transaction.prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM segments WHERE uuid = ?1 AND hidden = 0 AND shadow_hidden = 0 AND votes > -2
                      UNION ALL SELECT 1 FROM ai_segments WHERE uuid = ?1)",
                )?.query_row([&uuid], |row| row.get(0))?;
                if !exists { return Err(ApiError::not_found()); }
                credential.record(&transaction, "view_quarantined", &uuid, "")?;
                transaction.commit()?;
                return Ok(());
            }
            if transaction.execute(
                "UPDATE segments SET views = views + 1 WHERE uuid = ?1 AND hidden = 0 AND shadow_hidden = 0 AND votes > -2",
                [&uuid],
            )? == 0
                && transaction.execute(
                    "UPDATE ai_segments SET views = views + 1 WHERE uuid = ?1",
                    [&uuid],
                )? == 0
            {
                return Err(ApiError::not_found());
            }
            credential.record(&transaction, "view", &uuid, "")?;
            transaction.commit()?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::OK)
}

fn json_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(data)| data).map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError(StatusCode::PAYLOAD_TOO_LARGE, "request body too large")
        } else {
            ApiError::bad_request("invalid JSON body")
        }
    })
}

fn validate_part(part: &VideoPart) -> Result<(), ApiError> {
    if part.is_valid() {
        Ok(())
    } else {
        Err(ApiError::bad_request("invalid videoID or cid"))
    }
}

pub(crate) fn validate_uuid(uuid: &str) -> Result<(), ApiError> {
    if uuid.is_empty() || uuid.len() > 128 || uuid.chars().any(char::is_control) {
        Err(ApiError::bad_request("invalid UUID"))
    } else {
        Ok(())
    }
}
