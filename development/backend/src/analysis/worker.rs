use std::{
    collections::HashMap,
    ffi::OsString,
    future::pending,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, OnceLock},
    time::Duration,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::{NamedTempFile, TempPath};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout_at},
};

use crate::{model::VideoPart, policy::VideoFacts, settings};

const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Config {
    pub python: OsString,
    pub script: PathBuf,
    pub subtitles: PathBuf,
    pub options: Vec<(&'static str, OsString)>,
    pub parallelism: usize,
}

#[derive(Clone)]
pub struct Worker {
    probes: mpsc::Sender<Job<VideoFacts>>,
    jobs: mpsc::Sender<Job<Prediction>>,
    parallelism: usize,
}

pub struct PreparedVideo {
    pub facts: VideoFacts,
    input: Arc<TempPath>,
}

#[derive(Deserialize)]
pub struct Prediction {
    pub duration_s: f64,
    pub intervals: Vec<[f64; 2]>,
    pub input_kind: InputKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    Subtitle,
    Asr,
}

impl InputKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Subtitle => "subtitle",
            Self::Asr => "asr",
        }
    }
}

type Reply<T> = Result<T, String>;

struct Job<T> {
    part: VideoPart,
    input: Arc<TempPath>,
    started: Option<Arc<OnceLock<Instant>>>,
    reply: oneshot::Sender<Reply<T>>,
}

#[derive(Serialize)]
struct WorkerRequest<'a> {
    id: u64,
    #[serde(flatten)]
    part: &'a VideoPart,
    prepared: &'a Path,
}

#[derive(Deserialize)]
struct WorkerReply<T> {
    id: u64,
    bv: String,
    cid: String,
    result: Reply<T>,
}

impl Worker {
    pub fn start(config: Config) -> Self {
        let parallelism = config.parallelism;
        let config = Arc::new(config);
        let (probes, rx) = mpsc::channel(64);
        tokio::spawn(supervise(config.clone(), "prepare", PROBE_TIMEOUT, 1, rx));
        let (jobs, rx) = mpsc::channel(parallelism);
        tokio::spawn(supervise(config, "predict", JOB_TIMEOUT, parallelism, rx));
        Self {
            probes,
            jobs,
            parallelism,
        }
    }

    pub fn parallelism(&self) -> usize {
        self.parallelism
    }

    pub async fn prepare(&self, part: VideoPart) -> Reply<PreparedVideo> {
        let input =
            tokio::task::spawn_blocking(|| NamedTempFile::new().map(NamedTempFile::into_temp_path))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
        let input = Arc::new(input);
        let facts = request(&self.probes, part, input.clone(), None).await?;
        if !facts.duration.is_finite() || facts.duration <= 0.0 {
            return Err("subtitle worker returned an invalid video duration".into());
        }
        Ok(PreparedVideo { facts, input })
    }

    pub async fn predict(
        &self,
        part: VideoPart,
        prepared: PreparedVideo,
        started: Arc<OnceLock<Instant>>,
    ) -> Reply<Prediction> {
        request(&self.jobs, part, prepared.input, Some(started)).await
    }
}

async fn request<T>(
    jobs: &mpsc::Sender<Job<T>>,
    part: VideoPart,
    input: Arc<TempPath>,
    started: Option<Arc<OnceLock<Instant>>>,
) -> Reply<T> {
    let (reply, rx) = oneshot::channel();
    jobs.send(Job {
        part,
        input,
        started,
        reply,
    })
    .await
    .map_err(|_| "analysis worker stopped".to_owned())?;
    rx.await
        .map_err(|_| "analysis worker disconnected; see server log".to_owned())?
}

async fn supervise<T: DeserializeOwned>(
    config: Arc<Config>,
    mode: &str,
    time_limit: Duration,
    parallelism: usize,
    mut jobs: mpsc::Receiver<Job<T>>,
) {
    while let Some(first) = jobs.recv().await {
        if let Err(error) = session(&config, mode, time_limit, parallelism, first, &mut jobs).await
        {
            eprintln!("analysis worker ({mode}): {error}");
        }
    }
}

async fn session<T: DeserializeOwned>(
    config: &Config,
    mode: &str,
    time_limit: Duration,
    parallelism: usize,
    first: Job<T>,
    jobs: &mut mpsc::Receiver<Job<T>>,
) -> io::Result<()> {
    let mut command = Command::new(&config.python);
    command
        .arg("-u")
        .arg(&config.script)
        .arg(&config.subtitles)
        .arg(mode)
        .arg(parallelism.to_string())
        .env("PYTHONUTF8", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .envs(config.options.iter().map(|(key, value)| (*key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    for key in settings::SECRET_ENV {
        command.env_remove(key);
    }
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().expect("piped worker input");
    let mut lines = BufReader::new(child.stdout.take().expect("piped worker output")).lines();
    let mut id = 0_u64;
    let mut next = Some(first);
    let mut in_flight = HashMap::<u64, (Instant, Job<T>)>::new();
    let mut closed = false;
    loop {
        if let Some(job) = next.take() {
            let now = Instant::now();
            let deadline = now + time_limit;
            id = id.wrapping_add(1);
            let mut request = serde_json::to_vec(&WorkerRequest {
                id,
                part: &job.part,
                prepared: job.input.as_ref().as_ref(),
            })
            .map_err(io::Error::other)?;
            request.push(b'\n');
            timeout_at(deadline, async {
                input.write_all(&request).await?;
                input.flush().await
            })
            .await
            .map_err(io::Error::other)??;
            if let Some(started) = &job.started {
                let _ = started.set(now);
            }
            in_flight.insert(id, (deadline, job));
        }
        if closed && in_flight.is_empty() {
            return Ok(());
        }
        let deadline = in_flight.values().map(|(at, _)| *at).min();
        tokio::select! {
            line = lines.next_line() => {
                let line = line?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "Python exited"))?;
                let reply: WorkerReply<T> = serde_json::from_str(&line).map_err(io::Error::other)?;
                let Some((_, job)) = in_flight.remove(&reply.id) else {
                    return Err(io::Error::other("Python replied with an unknown job ID"));
                };
                if reply.bv != job.part.video_id || reply.cid != job.part.cid {
                    return Err(io::Error::other("Python replied for a different video part"));
                }
                let _ = job.reply.send(reply.result);
            }
            received = jobs.recv(), if !closed && in_flight.len() < parallelism => {
                closed = received.is_none();
                next = received;
            }
            () = async { match deadline { Some(at) => sleep_until(at).await, None => pending().await } } => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("Python {mode} exceeded {} seconds", time_limit.as_secs())));
            }
        }
    }
}
