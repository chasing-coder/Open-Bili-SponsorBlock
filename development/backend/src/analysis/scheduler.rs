use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinError, JoinSet},
    time::Instant,
};

use crate::{
    access::Credential,
    analysis::worker::{Prediction, PreparedVideo, Worker},
    db::Db,
    model::VideoPart,
    policy, segments,
};

type Reply = Result<Option<Prediction>, String>;

#[derive(Clone)]
pub struct Scheduler {
    jobs: mpsc::Sender<Job>,
}

struct Job {
    part: VideoPart,
    credential: Credential,
    prepared: PreparedVideo,
    started: Arc<OnceLock<Instant>>,
    reply: oneshot::Sender<Reply>,
}

impl Scheduler {
    pub fn start(db: Db, worker: Worker, policy: policy::Engine) -> Self {
        let (jobs, rx) = mpsc::channel(64);
        tokio::spawn(run(db, worker, policy, rx));
        Self { jobs }
    }

    pub async fn predict(
        &self,
        part: VideoPart,
        credential: Credential,
        prepared: PreparedVideo,
        started: Arc<OnceLock<Instant>>,
    ) -> Reply {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .send(Job {
                part,
                credential,
                prepared,
                started,
                reply,
            })
            .await
            .map_err(|_| "analysis scheduler stopped".to_owned())?;
        rx.await
            .map_err(|_| "analysis job was dropped".to_owned())?
    }
}

async fn run(db: Db, worker: Worker, policy: policy::Engine, mut jobs: mpsc::Receiver<Job>) {
    let mut queue = Vec::new();
    let mut running = JoinSet::new();
    let mut clock = 0.0_f64;
    let mut finishes = HashMap::<i64, f64>::new();
    loop {
        if running.len() == worker.parallelism() {
            report_completion(running.join_next().await);
        }
        if queue.is_empty() {
            let first = loop {
                tokio::select! {
                    job = jobs.recv() => break job,
                    done = running.join_next(), if !running.is_empty() => report_completion(done),
                }
            };
            let Some(first) = first else {
                break;
            };
            finishes.clear();
            finishes.insert(first.credential.user_id, clock);
            queue.push(first);
        }
        while let Ok(job) = jobs.try_recv() {
            finishes.entry(job.credential.user_id).or_insert(clock);
            queue.push(job);
        }
        let weights = weights(&db, &policy, &queue).await;
        let (index, finish) = queue
            .iter()
            .enumerate()
            .map(|(index, job)| {
                let user = job.credential.user_id;
                let weight = weights.get(index).copied().unwrap_or(1.0);
                (index, finishes[&user] + 1.0 / weight)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("scheduler queue has a job");
        let job = queue.remove(index);
        let user = job.credential.user_id;
        clock = clock.max(finish);
        if queue
            .iter()
            .any(|pending| pending.credential.user_id == user)
        {
            finishes.insert(user, finish);
        } else {
            finishes.remove(&user);
        }
        match reserve(&db, &policy, &job).await {
            Ok(true) => {
                let worker = worker.clone();
                running.spawn(async move {
                    let result = worker.predict(job.part, job.prepared, job.started).await;
                    let _ = job.reply.send(result.map(Some));
                });
            }
            Ok(false) => {
                let _ = job.reply.send(Ok(None));
            }
            Err(error) => {
                let _ = job.reply.send(Err(error));
            }
        }
    }
    while !running.is_empty() {
        report_completion(running.join_next().await);
    }
}

fn report_completion(result: Option<Result<(), JoinError>>) {
    if let Some(Err(error)) = result {
        eprintln!("analysis scheduler task: {error}");
    }
}

async fn weights(db: &Db, policy: &policy::Engine, queue: &[Job]) -> Vec<f64> {
    let targets: Vec<_> = queue
        .iter()
        .map(|job| (job.credential.user_id, job.prepared.facts))
        .collect();
    let policy = policy.clone();
    db.read(move |connection| {
        Ok(targets
            .into_iter()
            .map(|(user, video)| {
                policy
                    .current(connection, user, Some(video))
                    .map_or(1.0, |rules| rules.weight)
            })
            .collect())
    })
    .await
    .unwrap_or_default()
}

async fn reserve(db: &Db, policy: &policy::Engine, job: &Job) -> Result<bool, String> {
    let key = job.part.clone();
    let credential = job.credential.clone();
    let policy = policy.clone();
    let video = job.prepared.facts;
    db.write(move |connection| {
        if !credential.allow_ai || credential.ensure_active(connection).is_err() {
            return Ok(false);
        }
        if segments::has_human(connection, &key)? || segments::has_analysis(connection, &key)? {
            return Ok(false);
        }
        let policy = policy.current(connection, credential.user_id, Some(video))?;
        if policy.pending == 0 || policy.parallel == 0 {
            return Ok(false);
        }
        Ok(policy::reserve_job(
            connection,
            credential.user_id,
            policy.daily_jobs,
        )?)
    })
    .await
    .map_err(|error| error.to_string())
}
