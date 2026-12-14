pub mod probe;

use std::{path::PathBuf, time::Duration};

use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};

const PAGE_SIZE: usize = 30;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Downvote,
    Override,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Downvote => "downvote",
            Self::Override => "override",
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Applied,
    Quarantined,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Quarantined => "quarantined",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Actor {
    user_id: Option<i64>,
    credential_id: Option<i64>,
    name: String,
}

#[derive(Deserialize, Serialize)]
pub struct Analysis {
    analyzed_at: i64,
    input_kind: String,
}

#[derive(Deserialize, Serialize)]
pub struct Segment {
    uuid: String,
    start: f64,
    end: f64,
    duration: f64,
    category: String,
    original_category: String,
    action_type: String,
    votes: i64,
    views: i64,
    locked: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Event {
    video_id: String,
    cid: String,
    kind: Kind,
    status: Status,
    occurred_at: i64,
    actor: Actor,
    approved_by: Option<String>,
    analysis: Analysis,
    ai_segments: Vec<Segment>,
    human_segments: Vec<Segment>,
}

#[derive(Deserialize)]
pub struct Search {
    pub video_id: Option<String>,
    pub cid: Option<String>,
    pub kind: Option<Kind>,
    pub status: Option<Status>,
    pub before: Option<i64>,
}

#[derive(Serialize)]
pub struct Page {
    rows: Vec<Event>,
    next: Option<i64>,
}

#[derive(Clone)]
pub struct Store(PathBuf);

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    fn writer(&self) -> rusqlite::Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(2))?;
        let unrelated: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table'
                            AND name NOT IN ('training_feedback', 'sqlite_sequence'))",
            [],
            |row| row.get(0),
        )?;
        if unrelated {
            return Err(rusqlite::Error::InvalidPath(self.0.clone()));
        }
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(include_str!("../schema.sql"))?;
        Ok(db)
    }

    pub fn initialize(&self) -> rusqlite::Result<()> {
        self.writer().map(drop)
    }

    pub fn accept(&self, batch: Vec<probe::Delivery>) -> rusqlite::Result<Vec<i64>> {
        let mut db = self.writer()?;
        let tx = db.transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO training_feedback (event_key, video_id, cid, kind, status, occurred_at, payload)
                 SELECT ?1, json_extract(?2, '$.video_id'), json_extract(?2, '$.cid'),
                        json_extract(?2, '$.kind'), json_extract(?2, '$.status'),
                        json_extract(?2, '$.occurred_at'), ?2
                 WHERE true
                 ON CONFLICT (event_key) DO UPDATE SET status = excluded.status,
                     occurred_at = excluded.occurred_at, payload = excluded.payload
                 WHERE training_feedback.status = 'quarantined' AND excluded.status = 'applied'",
            )?;
            for event in &batch {
                insert.execute(params![event.key, event.payload])?;
            }
        }
        tx.commit()?;
        Ok(batch.into_iter().map(|delivery| delivery.id).collect())
    }

    pub fn search(&self, filters: &Search) -> rusqlite::Result<Page> {
        let db = Connection::open_with_flags(&self.0, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(1))?;
        let part = match (filters.video_id.is_some(), filters.cid.is_some()) {
            (true, true) => "AND video_id = ?2 AND cid = ?3",
            (true, false) => "AND video_id = ?2",
            (false, true) => "AND cid = ?3",
            (false, false) => "",
        };
        let mut stmt = db.prepare(&format!(
            "SELECT id, payload FROM training_feedback WHERE id < ?1 {part}
               AND (?4 IS NULL OR kind = ?4) AND (?5 IS NULL OR status = ?5)
             ORDER BY id DESC LIMIT ?6"
        ))?;
        let rows = stmt
            .query_map(
                params![
                    filters.before.unwrap_or(i64::MAX),
                    filters.video_id,
                    filters.cid,
                    filters.kind.map(Kind::name),
                    filters.status.map(Status::name),
                    PAGE_SIZE + 1,
                ],
                |row| {
                    let id = row.get::<_, i64>(0)?;
                    let payload = row.get::<_, String>(1)?;
                    let event: Event = serde_json::from_str(&payload).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                    Ok((id, event))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next = (rows.len() > PAGE_SIZE).then(|| rows[PAGE_SIZE - 1].0);
        Ok(Page {
            rows: rows
                .into_iter()
                .take(PAGE_SIZE)
                .map(|(_, event)| event)
                .collect(),
            next,
        })
    }
}
