use axum::body::Bytes;
use rusqlite::{Connection, ToSql, params};

use crate::{
    api::ApiError,
    model::{Segment, VideoPart},
};

pub const EMPTY: Bytes = Bytes::from_static(b"[]");

pub fn has_human(connection: &Connection, part: &VideoPart) -> rusqlite::Result<bool> {
    connection
        .prepare_cached(
            "SELECT EXISTS (
            SELECT 1 FROM segments s WHERE video_id = ?1 AND cid = ?2
            AND NOT EXISTS (SELECT 1 FROM credential_segments cs WHERE cs.segment_uuid = s.uuid
                            AND cs.review_state IN ('pending', 'rejected'))
        )",
        )?
        .query_row(params![part.video_id, part.cid], |row| row.get(0))
}

pub fn has_analysis(connection: &Connection, part: &VideoPart) -> rusqlite::Result<bool> {
    connection
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM ai_analyses WHERE video_id = ?1 AND cid = ?2)",
        )?
        .query_row(params![part.video_id, part.cid], |row| row.get(0))
}

pub fn recorded(connection: &Connection, part: &VideoPart) -> Result<Option<Bytes>, ApiError> {
    let (sql, source) = if has_human(connection, part)? {
        (
            "SELECT uuid, start_time, end_time, category, action_type, video_duration, votes, locked
             FROM segments s
             WHERE video_id = ?1 AND cid = ?2 AND hidden = 0 AND shadow_hidden = 0 AND votes > -2
               AND NOT EXISTS (SELECT 1 FROM credential_segments cs WHERE cs.segment_uuid = s.uuid
                               AND cs.review_state IN ('pending', 'rejected'))
             ORDER BY start_time, end_time, action_type, original_category",
            "human",
        )
    } else if has_analysis(connection, part)? {
        (
            "SELECT uuid, start_time, end_time, category, 'skip', video_duration, votes, 0
             FROM ai_segments WHERE video_id = ?1 AND cid = ?2 ORDER BY start_time, end_time",
            "ai",
        )
    } else {
        return Ok(None);
    };

    encode(
        connection,
        part,
        sql,
        source,
        params![part.video_id, part.cid],
    )
    .map(Some)
}

pub fn personalized(
    connection: &Connection,
    part: &VideoPart,
    user: i64,
) -> Result<Option<Bytes>, ApiError> {
    let rejected: bool = connection.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM ai_segments a JOIN ai_user_rejections r ON r.segment_uuid = a.uuid
                        WHERE a.video_id = ?1 AND a.cid = ?2 AND r.user_id = ?3)",
    )?.query_row(params![part.video_id, part.cid, user], |row| row.get(0))?;
    if !rejected || has_human(connection, part)? {
        return Ok(None);
    }
    encode(connection, part,
        "SELECT a.uuid, a.start_time, a.end_time, a.category, 'skip', a.video_duration, a.votes, 0
         FROM ai_segments a WHERE a.video_id = ?1 AND a.cid = ?2
           AND NOT EXISTS (SELECT 1 FROM ai_user_rejections r WHERE r.user_id = ?3 AND r.segment_uuid = a.uuid)
         ORDER BY a.start_time, a.end_time",
        "ai", params![part.video_id, part.cid, user]).map(Some)
}

fn encode(
    connection: &Connection,
    part: &VideoPart,
    sql: &str,
    source: &'static str,
    values: &[&dyn ToSql],
) -> Result<Bytes, ApiError> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(values, |row| {
        Ok(Segment {
            cid: part.cid.clone(),
            uuid: row.get(0)?,
            segment: [row.get(1)?, row.get(2)?],
            category: row.get(3)?,
            action_type: row.get(4)?,
            video_duration: row.get(5)?,
            votes: row.get(6)?,
            locked: row.get(7)?,
            source,
        })
    })?;
    let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    if items.is_empty() {
        return Ok(EMPTY);
    }
    let body = serde_json::to_vec(&items).map_err(ApiError::internal)?;
    Ok(Bytes::from(body.into_boxed_slice()))
}
