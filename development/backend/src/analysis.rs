mod scheduler;
pub(crate) mod training;
pub(crate) mod worker;

use scheduler::Scheduler;
use worker::{Prediction, Worker};

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, header},
    response::Response,
};
use futures_util::stream;
use rusqlite::{TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    sync::watch,
    time::{Instant, MissedTickBehavior, interval_at, sleep_until},
};

use crate::{
    access::Credential,
    api::ApiError,
    cache::ResultCache,
    db::Db,
    model::VideoPart,
    policy::{self, Policy},
    segments::{self, EMPTY},
};

const MAX_PENDING: usize = 64;
const MAX_TRACKED: usize = 256;
const MAX_WAIT: Duration = Duration::from_secs(45);
const HEARTBEAT: Duration = Duration::from_secs(2);
const RETRY_DELAY: Duration = Duration::from_secs(60);
const LOAD_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
type Waiter = watch::Receiver<Option<Bytes>>;

#[derive(Clone)]
struct Inference {
    worker: Worker,
    scheduler: Scheduler,
}

#[derive(Clone)]
pub struct Analysis {
    db: Db,
    cache: Arc<ResultCache>,
    inference: Option<Inference>,
    policy: policy::Engine,
    flights: Arc<Mutex<HashMap<VideoPart, Flight>>>,
}

enum Flight {
    Pending {
        waiter: Waiter,
        queued_at: Instant,
        started: Arc<OnceLock<Instant>>,
        user_id: i64,
        scheduled: bool,
    },
    RetryAfter {
        deadline: Instant,
        user_id: i64,
    },
}

#[derive(Default, Serialize)]
pub struct QueueSnapshot {
    queued: usize,
    running: usize,
    inference_slots: usize,
    cooldown: usize,
    jobs: Vec<QueueJob>,
}

#[derive(Serialize)]
struct QueueJob {
    #[serde(flatten)]
    part: VideoPart,
    state: QueueState,
    seconds: u64,
    #[serde(rename = "userID")]
    user_id: String,
    #[serde(rename = "displayName", skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum QueueState {
    Running,
    Queued,
    Cooldown,
}

impl Analysis {
    pub fn new(
        db: Db,
        cache: Arc<ResultCache>,
        worker: Option<Worker>,
        policy: policy::Engine,
    ) -> Self {
        let inference = worker.map(|worker| Inference {
            scheduler: Scheduler::start(db.clone(), worker.clone(), policy.clone()),
            worker,
        });
        let flights = Arc::new(Mutex::new(HashMap::new()));
        tokio::spawn(sample_queue(Arc::downgrade(&flights), policy.clone()));
        tokio::spawn(watch_public_revision(db.clone(), Arc::downgrade(&cache)));
        Self {
            db,
            cache,
            inference,
            policy,
            flights,
        }
    }

    pub fn has_pending_for(&self, video_id: &str, cid: Option<&str>) -> bool {
        self.flights
            .lock()
            .expect("analysis flight lock")
            .iter()
            .any(|(part, flight)| {
                matches!(flight, Flight::Pending { .. })
                    && part.video_id == video_id
                    && cid.is_none_or(|cid| part.cid == cid)
            })
    }

    pub async fn queue_snapshot(&self) -> Result<QueueSnapshot, ApiError> {
        let now = Instant::now();
        let mut snapshot = QueueSnapshot {
            inference_slots: self
                .inference
                .as_ref()
                .map_or(0, |ai| ai.worker.parallelism()),
            ..QueueSnapshot::default()
        };
        let mut jobs = Vec::new();
        {
            let flights = self.flights.lock().expect("analysis flight lock");
            for (part, flight) in flights.iter() {
                let (state, seconds, owner) = match flight {
                    Flight::Pending {
                        queued_at,
                        started,
                        user_id,
                        ..
                    } => match started.get() {
                        Some(started) => {
                            snapshot.running += 1;
                            (
                                QueueState::Running,
                                now.saturating_duration_since(*started).as_secs(),
                                *user_id,
                            )
                        }
                        None => {
                            snapshot.queued += 1;
                            (
                                QueueState::Queued,
                                now.saturating_duration_since(*queued_at).as_secs(),
                                *user_id,
                            )
                        }
                    },
                    Flight::RetryAfter { deadline, user_id } if *deadline > now => {
                        snapshot.cooldown += 1;
                        let remaining = *deadline - now;
                        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
                        (QueueState::Cooldown, seconds, *user_id)
                    }
                    Flight::RetryAfter { .. } => continue,
                };
                jobs.push((part.clone(), state, seconds, owner));
            }
        }
        if jobs.is_empty() {
            return Ok(snapshot);
        }
        let owners: HashSet<_> = jobs.iter().map(|(_, _, _, owner)| *owner).collect();
        let ids = serde_json::to_string(&owners).map_err(ApiError::internal)?;
        let visible: HashMap<i64, String> = self
            .db
            .read(move |db| {
                Ok(db
                    .prepare_cached(
                        "SELECT id, display_name FROM users WHERE id IN (SELECT value FROM json_each(?1))
                 AND NOT EXISTS (SELECT 1 FROM queue_hidden_users WHERE user_id = users.id)",
                    )?
                    .query_map([ids], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        snapshot.jobs = jobs
            .into_iter()
            .map(|(part, state, seconds, owner)| {
                let name = visible.get(&owner);
                QueueJob {
                    part,
                    state,
                    seconds,
                    user_id: if name.is_some() {
                        owner.to_string()
                    } else {
                        "侠名".to_owned()
                    },
                    display_name: name.filter(|name| !name.trim().is_empty()).cloned(),
                }
            })
            .collect();
        snapshot.jobs.sort_unstable_by(|a, b| {
            a.state
                .cmp(&b.state)
                .then_with(|| a.part.video_id.cmp(&b.part.video_id))
                .then_with(|| a.part.cid.cmp(&b.part.cid))
        });
        Ok(snapshot)
    }

    pub async fn query(
        &self,
        part: VideoPart,
        admission: Option<(Credential, Policy)>,
    ) -> Result<Response, ApiError> {
        let (cached, revision) = self.cache.get(&part);
        if let Some(body) = cached {
            return Ok(json_response(Body::from(body)));
        }
        if let Some(body) = self.recorded(part.clone()).await? {
            self.cache.insert_if_current(part, body.clone(), revision);
            return Ok(json_response(Body::from(body)));
        }
        Ok(
            match admission
                .and_then(|(credential, rules)| self.get_or_start(part, credential, rules))
            {
                Some(waiter) => wait_response(waiter),
                None => json_response(Body::from(EMPTY)),
            },
        )
    }

    fn get_or_start(
        &self,
        part: VideoPart,
        credential: Credential,
        rules: Policy,
    ) -> Option<Waiter> {
        let inference = self.inference.clone()?;
        let mut flights = self.flights.lock().expect("analysis flight lock");
        let now = Instant::now();
        flights.retain(
            |_, entry| !matches!(entry, Flight::RetryAfter { deadline, .. } if *deadline <= now),
        );
        match flights.get(&part) {
            Some(Flight::Pending { waiter, .. }) => return Some(waiter.clone()),
            Some(Flight::RetryAfter { .. }) => return None,
            None => {}
        }
        if rules.spent_jobs >= rules.daily_jobs || flights.len() >= MAX_TRACKED
            || flights
                .values()
                .filter(|entry| matches!(entry, Flight::Pending { .. }))
                .count()
                >= MAX_PENDING
            || flights.values().filter(|entry| matches!(entry, Flight::Pending { user_id, .. } if *user_id == credential.user_id)).count() >= rules.pending
        {
            return None;
        }
        let (done, waiter) = watch::channel(None);
        let started = Arc::new(OnceLock::new());
        flights.insert(
            part.clone(),
            Flight::Pending {
                waiter: waiter.clone(),
                queued_at: now,
                started: started.clone(),
                user_id: credential.user_id,
                scheduled: false,
            },
        );
        let analysis = self.clone();
        let user_id = credential.user_id;
        tokio::spawn(async move {
            let result = analysis
                .run(inference, part.clone(), credential, started, rules.parallel)
                .await;
            let mut flights = analysis.flights.lock().expect("analysis flight lock");
            match result {
                Ok(body) => {
                    done.send_replace(Some(body));
                    flights.remove(&part);
                }
                Err(error) => {
                    eprintln!("analysis {} / {}: {error}", part.video_id, part.cid);
                    done.send_replace(Some(EMPTY));
                    flights.insert(
                        part,
                        Flight::RetryAfter {
                            deadline: Instant::now() + RETRY_DELAY,
                            user_id,
                        },
                    );
                }
            }
        });
        Some(waiter)
    }

    async fn recorded(&self, part: VideoPart) -> Result<Option<Bytes>, ApiError> {
        self.db
            .read(move |connection| {
                let transaction = connection.unchecked_transaction()?;
                segments::recorded(&transaction, &part)
            })
            .await
    }

    fn mark_scheduled(&self, part: &VideoPart, owner: i64, limit: usize) -> bool {
        let mut flights = self.flights.lock().expect("analysis flight lock");
        let scheduled = flights
            .values()
            .filter(|entry| matches!(entry, Flight::Pending { user_id, scheduled: true, .. } if *user_id == owner))
            .count();
        if scheduled >= limit {
            return false;
        }
        let Some(Flight::Pending { scheduled, .. }) = flights.get_mut(part) else {
            return false;
        };
        *scheduled = true;
        true
    }

    async fn run(
        &self,
        inference: Inference,
        part: VideoPart,
        credential: Credential,
        started: Arc<OnceLock<Instant>>,
        initial_parallel: usize,
    ) -> Result<Bytes, String> {
        // A human submission can win before the job starts, or while the worker is busy.
        let analysis_failure = |error: ApiError| error.to_string();
        if let Some(body) = self
            .recorded(part.clone())
            .await
            .map_err(analysis_failure)?
        {
            return Ok(body);
        }
        let outcome = async {
            let prepared = inference.worker.prepare(part.clone()).await?;
            let rules = self
                .policy
                .resolve(credential.user_id, Some(prepared.facts))
                .await
                .map_err(analysis_failure)?;
            let limit = if rules.parallel < initial_parallel {
                rules.pending.min(rules.parallel)
            } else {
                rules.pending
            };
            if rules.spent_jobs >= rules.daily_jobs
                || !self.mark_scheduled(&part, credential.user_id, limit)
            {
                return Ok(None);
            }
            inference
                .scheduler
                .predict(part.clone(), credential, prepared, started)
                .await
        }
        .await;
        let prediction = match outcome {
            Ok(Some(prediction)) => prediction,
            Ok(None) => {
                return Ok(self
                    .recorded(part)
                    .await
                    .map_err(analysis_failure)?
                    .unwrap_or(EMPTY));
            }
            Err(error) => {
                return self
                    .recorded(part)
                    .await
                    .map_err(analysis_failure)?
                    .ok_or(error);
            }
        };
        validate_prediction(&prediction)?;
        let cache = self.cache.clone();
        self.db.write(move |connection| {
            let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !segments::has_human(&transaction, &part)? && !segments::has_analysis(&transaction, &part)? {
                transaction.execute(
                    "INSERT INTO ai_analyses (video_id, cid, input_kind) VALUES (?1, ?2, ?3)",
                    params![part.video_id, part.cid, prediction.input_kind.name()],
                )?;
                let mut insert = transaction.prepare_cached(
                    "INSERT INTO ai_segments (uuid, video_id, cid, start_time, end_time, video_duration)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for [start, end] in prediction.intervals {
                    let uuid = ai_uuid(&part, start, end);
                    insert.execute(params![uuid, part.video_id, part.cid, start, end, prediction.duration_s])?;
                }
            }
            let body = segments::recorded(&transaction, &part)?.unwrap_or(EMPTY);
            transaction.commit()?;
            cache.publish(part, body.clone());
            Ok(body)
        }).await.map_err(analysis_failure)
    }
}

async fn sample_queue(flights: Weak<Mutex<HashMap<VideoPart, Flight>>>, policy: policy::Engine) {
    let mut ticks = interval_at(Instant::now() + LOAD_SAMPLE_INTERVAL, LOAD_SAMPLE_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let Some(flights) = flights.upgrade() else {
            return;
        };
        let depth = flights
            .lock()
            .expect("analysis flight lock")
            .values()
            .filter(
                |entry| matches!(entry, Flight::Pending { started, .. } if started.get().is_none()),
            )
            .count();
        policy.set_queue_depth(depth);
    }
}

async fn watch_public_revision(db: Db, cache: Weak<ResultCache>) {
    let mut previous = 0_i64;
    let mut poll = tokio::time::interval(Duration::from_secs(1));
    loop {
        poll.tick().await;
        let Some(cache) = cache.upgrade() else {
            return;
        };
        let revision = db
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT revision FROM public_revision WHERE id = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await;
        if let Ok(revision) = revision
            && revision != previous
        {
            cache.clear();
            previous = revision;
        }
    }
}

fn validate_prediction(prediction: &Prediction) -> Result<(), String> {
    let duration = prediction.duration_s;
    let mut previous_end = 0.0;
    if !duration.is_finite() || duration <= 0.0 {
        return Err("model produced an invalid duration".into());
    }
    for &[start, end] in &prediction.intervals {
        if !(start >= previous_end && start < end && end <= duration) {
            return Err("model produced an invalid or overlapping interval".into());
        }
        previous_end = end;
    }
    Ok(())
}

fn ai_uuid(part: &VideoPart, start: f64, end: f64) -> String {
    let mut hash = Sha256::new();
    hash.update(part.video_id.as_bytes());
    hash.update([0]);
    hash.update(part.cid.as_bytes());
    hash.update(start.to_le_bytes());
    hash.update(end.to_le_bytes());
    format!("ai-{:x}", hash.finalize())
}

pub fn json_response(body: Body) -> Response {
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn wait_response(waiter: Waiter) -> Response {
    let now = Instant::now();
    let deadline = now + MAX_WAIT;
    let mut heartbeat = interval_at(now, HEARTBEAT);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let chunks = stream::unfold(Some((waiter, heartbeat)), move |state| async move {
        let (mut waiter, mut heartbeat) = state?;
        let result = waiter.borrow_and_update().clone();
        if let Some(result) = result {
            return Some((Ok::<_, Infallible>(result), None));
        }
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => Some((Ok(EMPTY), None)),
            _ = waiter.changed() => {
                let body = waiter.borrow_and_update().clone().unwrap_or(EMPTY);
                Some((Ok(body), None))
            }
            _ = heartbeat.tick() => Some((Ok(Bytes::from_static(b" ")), Some((waiter, heartbeat)))),
        }
    });
    let mut response = json_response(Body::from_stream(chunks));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test(start_paused = true)]
    async fn cold_response_sends_whitespace_then_one_json_document() {
        let (done, waiter) = watch::channel(None);
        let mut chunks = wait_response(waiter).into_body().into_data_stream();
        assert_eq!(chunks.next().await.unwrap().unwrap(), " ");
        let time = Instant::now();
        assert_eq!(chunks.next().await.unwrap().unwrap(), " ");
        assert!(Instant::now() - time >= HEARTBEAT);
        let body = Bytes::from_static(b"[{\"source\":\"ai\"}]");
        done.send_replace(Some(body.clone()));
        assert_eq!(chunks.next().await.unwrap().unwrap(), body);
        assert!(chunks.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn timed_out_request_leaves_analysis_running() {
        let (done, waiter) = watch::channel(None);
        let mut chunks = wait_response(waiter).into_body().into_data_stream();
        let time = Instant::now();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.unwrap();
            if chunk == EMPTY {
                assert!(Instant::now() - time >= MAX_WAIT);
                assert!(done.borrow().is_none());
                assert!(chunks.next().await.is_none());
                return;
            }
            assert_eq!(chunk, " ");
        }
        panic!("missing empty JSON document at deadline");
    }
}
