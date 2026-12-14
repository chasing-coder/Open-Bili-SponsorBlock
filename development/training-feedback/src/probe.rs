use rusqlite::{Connection, Row, params};
use uuid::Uuid;

use crate::{Actor, Analysis, Event, Kind, Segment, Status};

pub const BATCH_SIZE: usize = 32;

pub struct Delivery {
    pub id: i64,
    pub(super) key: String,
    pub(super) payload: String,
}

pub enum Author<'a> {
    Credential(i64),
    Admin(&'a str),
}

pub fn install(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS training_feedback_outbox (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            event_key TEXT NOT NULL,
            status TEXT NOT NULL,
            payload TEXT NOT NULL,
            UNIQUE (event_key, status)
        ) STRICT;",
    )
}

pub fn pending(db: &Connection) -> rusqlite::Result<Vec<Delivery>> {
    db.prepare_cached(
        "SELECT id, event_key, payload FROM training_feedback_outbox ORDER BY id LIMIT ?1",
    )?
    .query_map([BATCH_SIZE], |row| {
        Ok(Delivery {
            id: row.get(0)?,
            key: row.get(1)?,
            payload: row.get(2)?,
        })
    })?
    .collect()
}

pub fn acknowledge(db: &mut Connection, ids: &[i64]) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    {
        let mut stmt = tx.prepare_cached("DELETE FROM training_feedback_outbox WHERE id = ?1")?;
        for id in ids {
            stmt.execute([id])?;
        }
    }
    tx.commit()
}

pub fn downvote(
    db: &Connection,
    video_id: &str,
    cid: &str,
    uuid: &str,
    credential_id: i64,
    status: Status,
) -> rusqlite::Result<()> {
    let ai_segments = ai_segments(db, video_id, cid, Some(uuid))?;
    if ai_segments.is_empty() {
        return Ok(());
    }
    let actor = actor(db, Author::Credential(credential_id))?;
    let key = format!(
        "downvote:{}:{uuid}",
        actor.user_id.expect("credential account id")
    );
    let event = Event {
        video_id: video_id.into(),
        cid: cid.into(),
        kind: Kind::Downvote,
        status,
        occurred_at: db.query_row("SELECT unixepoch()", [], |row| row.get(0))?,
        actor,
        approved_by: None,
        analysis: analysis(db, video_id, cid)?,
        ai_segments,
        human_segments: Vec::new(),
    };
    enqueue(db, &key, &event)
}

pub fn replacement(
    db: &Connection,
    video_id: &str,
    cid: &str,
    human_ids: &[&str],
    author: Author<'_>,
    approved_by: Option<&str>,
) -> rusqlite::Result<()> {
    let ai_segments = ai_segments(db, video_id, cid, None)?;
    if ai_segments.is_empty() {
        return Ok(());
    }
    let mut human = db.prepare_cached(
        "SELECT uuid, start_time, end_time, video_duration, category, original_category,
                action_type, votes, views, locked FROM segments WHERE uuid = ?1",
    )?;
    let human_segments = human_ids
        .iter()
        .map(|uuid| human.query_row([uuid], segment))
        .collect::<rusqlite::Result<_>>()?;
    let event = Event {
        video_id: video_id.into(),
        cid: cid.into(),
        kind: Kind::Override,
        status: Status::Applied,
        occurred_at: db.query_row("SELECT unixepoch()", [], |row| row.get(0))?,
        actor: actor(db, author)?,
        approved_by: approved_by.map(str::to_owned),
        analysis: analysis(db, video_id, cid)?,
        ai_segments,
        human_segments,
    };
    enqueue(db, &format!("override:{}", Uuid::new_v4().simple()), &event)
}

fn enqueue(db: &Connection, key: &str, event: &Event) -> rusqlite::Result<()> {
    let payload = serde_json::to_string(event)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    db.prepare_cached(
        "INSERT INTO training_feedback_outbox (event_key, status, payload) VALUES (?1, ?2, ?3)
         ON CONFLICT (event_key, status) DO NOTHING",
    )?
    .execute(params![key, event.status.name(), payload])?;
    Ok(())
}

fn actor(db: &Connection, author: Author<'_>) -> rusqlite::Result<Actor> {
    match author {
        Author::Credential(id) => db.prepare_cached(
            "SELECT c.user_id, u.display_name FROM credentials c JOIN users u ON u.id = c.user_id
             WHERE c.id = ?1",
        )?.query_row([id], |row| Ok(Actor {
            user_id: Some(row.get(0)?), credential_id: Some(id), name: row.get(1)?,
        })),
        Author::Admin(name) => Ok(Actor { user_id: None, credential_id: None, name: name.into() }),
    }
}

fn analysis(db: &Connection, video_id: &str, cid: &str) -> rusqlite::Result<Analysis> {
    db.prepare_cached(
        "SELECT analyzed_at, input_kind FROM ai_analyses WHERE video_id = ?1 AND cid = ?2",
    )?
    .query_row(params![video_id, cid], |row| {
        Ok(Analysis {
            analyzed_at: row.get(0)?,
            input_kind: row.get(1)?,
        })
    })
}

fn ai_segments(
    db: &Connection,
    video_id: &str,
    cid: &str,
    uuid: Option<&str>,
) -> rusqlite::Result<Vec<Segment>> {
    db.prepare_cached(
        "SELECT a.uuid, a.start_time, a.end_time, a.video_duration, a.category,
                COALESCE(b.category, 'sponsor'), 'skip', a.votes, a.views, 0
         FROM ai_segments a LEFT JOIN ai_category_baselines b ON b.segment_uuid = a.uuid
         WHERE a.video_id = ?1 AND a.cid = ?2 AND (?3 IS NULL OR a.uuid = ?3)
         ORDER BY a.start_time, a.end_time, a.uuid",
    )?
    .query_map(params![video_id, cid, uuid], segment)?
    .collect()
}

fn segment(row: &Row<'_>) -> rusqlite::Result<Segment> {
    Ok(Segment {
        uuid: row.get(0)?,
        start: row.get(1)?,
        end: row.get(2)?,
        duration: row.get(3)?,
        category: row.get(4)?,
        original_category: row.get(5)?,
        action_type: row.get(6)?,
        votes: row.get(7)?,
        views: row.get(8)?,
        locked: row.get(9)?,
    })
}
