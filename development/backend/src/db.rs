use std::{
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use rusqlite::{Connection, OpenFlags};
use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::api::ApiError;

type WriteJob = Box<dyn FnOnce(&mut Connection) + Send>;

#[derive(Clone)]
pub struct Db {
    readers: Arc<Mutex<Vec<Connection>>>,
    read_slots: Arc<Semaphore>,
    writer: mpsc::Sender<WriteJob>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let writer = Connection::open(path)?;
        writer.busy_timeout(Duration::from_secs(5))?;
        writer.pragma_update(None, "journal_mode", "WAL")?;
        writer.pragma_update(None, "synchronous", "NORMAL")?;
        writer.pragma_update(None, "foreign_keys", true)?;
        writer.execute_batch(include_str!("../schema.sql"))?;
        obsb_training_feedback::probe::install(&writer)?;

        let reader_count = thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8));
        let mut readers = Vec::with_capacity(reader_count);
        for _ in 0..reader_count {
            let reader = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            reader.busy_timeout(Duration::from_secs(5))?;
            readers.push(reader);
        }

        let (tx, mut rx) = mpsc::channel::<WriteJob>(256);
        thread::Builder::new()
            .name("sqlite-writer".into())
            .spawn(move || {
                let mut writer = writer;
                while let Some(job) = rx.blocking_recv() {
                    job(&mut writer);
                }
            })?;

        Ok(Self {
            readers: Arc::new(Mutex::new(readers)),
            read_slots: Arc::new(Semaphore::new(reader_count)),
            writer: tx,
        })
    }

    pub async fn read<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ApiError> + Send + 'static,
    {
        let permit = self
            .read_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(ApiError::internal)?;
        let readers = self.readers.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let reader = readers
                .lock()
                .expect("reader pool mutex")
                .pop()
                .expect("read permit reserves one connection");
            let result = f(&reader);
            readers.lock().expect("reader pool mutex").push(reader);
            result
        })
        .await
        .map_err(ApiError::internal)?
    }

    pub async fn write<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, ApiError> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        self.writer
            .try_send(Box::new(move |connection| {
                let _ = tx.send(f(connection));
            }))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => ApiError::unavailable(),
                mpsc::error::TrySendError::Closed(_) => ApiError::internal("SQLite writer stopped"),
            })?;
        rx.await.map_err(ApiError::internal)?
    }
}
