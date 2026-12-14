use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Audit, require_match};
use crate::{
    api::{ApiError, validate_uuid},
    model::{Action, Category, VideoPart},
};

const PAGE_SIZE: usize = 40;

#[derive(Deserialize)]
pub(super) struct Search {
    #[serde(rename = "videoID")]
    video_id: Option<String>,
    cid: Option<String>,
    uuid: Option<String>,
    #[serde(default)]
    offset: u32,
}

#[derive(Serialize)]
pub(super) struct RecordPage {
    rows: Vec<Record>,
    next_offset: Option<u32>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Record {
    Segment(SegmentRow),
    Analysis(AnalysisRow),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SegmentRow {
    #[serde(flatten)]
    part: VideoPart,
    uuid: String,
    source: Source,
    segment: [f64; 2],
    category: String,
    action_type: String,
    video_duration: f64,
    votes: i64,
    views: i64,
    locked: bool,
    hidden: bool,
    shadow_hidden: bool,
    review_state: Option<String>,
    user_id: Option<i64>,
    legacy: bool,
}

#[derive(Serialize)]
struct AnalysisRow {
    #[serde(flatten)]
    part: VideoPart,
    source: &'static str,
    input_kind: String,
    analyzed_at: i64,
}

pub(super) fn search(db: &Connection, query: &Search) -> Result<RecordPage, ApiError> {
    validate_scope(query.video_id.as_deref(), query.cid.as_deref())?;
    let (column, key) = if let Some(uuid) = &query.uuid {
        validate_uuid(uuid)?;
        ("uuid", uuid)
    } else if let Some(bv) = &query.video_id {
        ("video_id", bv)
    } else if let Some(cid) = &query.cid {
        ("cid", cid)
    } else {
        return Err(ApiError(StatusCode::BAD_REQUEST, "enter a BV, CID or UUID"));
    };

    let filter = format!(
        "WHERE s.{column} = ?1 AND (?2 IS NULL OR s.video_id = ?2) AND (?3 IS NULL OR s.cid = ?3)"
    );
    let mut sql = format!(
        "SELECT 'human' AS source, s.video_id, s.cid, s.uuid, s.start_time, s.end_time, s.category,
                s.action_type, s.video_duration, s.votes, s.views, s.locked, s.hidden, s.shadow_hidden,
                c.review_state, NULL, NULL, a.user_id, l.segment_uuid IS NOT NULL
         FROM segments s LEFT JOIN credential_segments c ON c.segment_uuid = s.uuid
         LEFT JOIN credentials a ON a.id = c.credential_id
         LEFT JOIN legacy_segment_attribution l ON l.segment_uuid = s.uuid {filter}
         UNION ALL
         SELECT 'ai', s.video_id, s.cid, s.uuid, s.start_time, s.end_time, s.category,
                'skip', s.video_duration, s.votes, s.views, 0, 0, 0, NULL, NULL, NULL, NULL, 0
         FROM ai_segments s {filter}"
    );
    if query.uuid.is_none() {
        sql.push_str(&format!(
            " UNION ALL
             SELECT 'analysis', s.video_id, s.cid, NULL, NULL, NULL, NULL, NULL, NULL,
                    0, 0, 0, 0, 0, NULL, s.input_kind, s.analyzed_at, NULL, 0
             FROM ai_analyses s {filter}"
        ));
    }
    sql.push_str(" ORDER BY video_id, cid, source, start_time, uuid LIMIT ?4 OFFSET ?5");
    let mut rows = db
        .prepare_cached(&sql)?
        .query_map(
            params![key, query.video_id, query.cid, PAGE_SIZE + 1, query.offset],
            |row| {
                let part = VideoPart {
                    video_id: row.get(1)?,
                    cid: row.get(2)?,
                };
                let source: String = row.get(0)?;
                if source == "analysis" {
                    return Ok(Record::Analysis(AnalysisRow {
                        part,
                        source: "analysis",
                        input_kind: row.get(15)?,
                        analyzed_at: row.get(16)?,
                    }));
                }
                Ok(Record::Segment(SegmentRow {
                    part,
                    uuid: row.get(3)?,
                    source: if source == "human" {
                        Source::Human
                    } else {
                        Source::Ai
                    },
                    segment: [row.get(4)?, row.get(5)?],
                    category: row.get(6)?,
                    action_type: row.get(7)?,
                    video_duration: row.get(8)?,
                    votes: row.get(9)?,
                    views: row.get(10)?,
                    locked: row.get(11)?,
                    hidden: row.get(12)?,
                    shadow_hidden: row.get(13)?,
                    review_state: row.get(14)?,
                    user_id: row.get(17)?,
                    legacy: row.get(18)?,
                }))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_offset = if rows.len() > PAGE_SIZE {
        rows.pop();
        query.offset.checked_add(PAGE_SIZE as u32)
    } else {
        None
    };
    Ok(RecordPage { rows, next_offset })
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Human,
    Ai,
}

impl Source {
    fn table(self) -> &'static str {
        match self {
            Self::Human => "segments",
            Self::Ai => "ai_segments",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Mutation {
    Create {
        #[serde(flatten)]
        part: VideoPart,
        #[serde(flatten)]
        fields: Fields,
    },
    Update {
        uuid: String,
        source: Source,
        #[serde(flatten)]
        fields: Fields,
    },
    Delete {
        uuid: String,
        source: Source,
    },
    Purge {
        #[serde(flatten)]
        scope: Scope,
        ai_only: bool,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Fields {
    segment: [f64; 2],
    category: Category,
    action_type: Action,
    video_duration: f64,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    hidden: bool,
}

impl Fields {
    fn validate(&self) -> Result<(), ApiError> {
        if !self.video_duration.is_finite()
            || self.video_duration <= 0.0
            || !self.category.supports(self.action_type.name())
            || !self
                .action_type
                .valid_interval(self.segment, self.video_duration)
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid segment for category, action or duration",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
pub(super) struct Scope {
    #[serde(rename = "videoID")]
    pub video_id: String,
    pub cid: Option<String>,
}

impl From<VideoPart> for Scope {
    fn from(part: VideoPart) -> Self {
        Self {
            video_id: part.video_id,
            cid: Some(part.cid),
        }
    }
}

fn validate_scope(video: Option<&str>, cid: Option<&str>) -> Result<(), ApiError> {
    if video.is_some_and(|video| !VideoPart::valid_video_id(video))
        || cid.is_some_and(|cid| !VideoPart::valid_cid(cid))
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid videoID or cid"));
    }
    Ok(())
}

pub(super) struct Change {
    pub audit: Audit,
    pub scope: Scope,
}

pub(super) fn apply(
    db: &Connection,
    action: &Mutation,
    operator: &str,
) -> Result<Change, ApiError> {
    match action {
        Mutation::Create { part, fields } => create(db, part, fields, operator),
        Mutation::Update {
            uuid,
            source,
            fields,
        } => update(db, uuid, *source, fields),
        Mutation::Delete { uuid, source } => delete(db, uuid, *source),
        Mutation::Purge { scope, ai_only } => purge(db, scope, *ai_only),
    }
}

fn unique_human(
    db: &Connection,
    part: &VideoPart,
    fields: &Fields,
    category: &str,
    exclude: Option<&str>,
) -> Result<(), ApiError> {
    let duplicate = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM segments WHERE video_id = ?1 AND cid = ?2
           AND start_time = ?3 AND end_time = ?4 AND action_type = ?5 AND original_category = ?6
           AND hidden = 0 AND shadow_hidden = 0 AND votes > -2 AND (?7 IS NULL OR uuid <> ?7))",
        params![
            part.video_id,
            part.cid,
            fields.segment[0],
            fields.segment[1],
            fields.action_type.name(),
            category,
            exclude
        ],
        |row| row.get::<_, bool>(0),
    )?;
    if duplicate {
        return Err(ApiError(StatusCode::CONFLICT, "segment already exists"));
    }
    Ok(())
}

fn create(
    db: &Connection,
    part: &VideoPart,
    fields: &Fields,
    operator: &str,
) -> Result<Change, ApiError> {
    validate_scope(Some(&part.video_id), Some(&part.cid))?;
    fields.validate()?;
    let category = fields.category.name();
    unique_human(db, part, fields, category, None)?;
    let uuid = Uuid::new_v4().simple().to_string();
    db.execute(
        "INSERT INTO segments (uuid, video_id, cid, start_time, end_time, video_duration,
                               original_category, category, action_type, locked, hidden)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10)",
        params![
            uuid,
            part.video_id,
            part.cid,
            fields.segment[0],
            fields.segment[1],
            fields.video_duration,
            category,
            fields.action_type.name(),
            fields.locked,
            fields.hidden
        ],
    )?;
    if !fields.hidden {
        obsb_training_feedback::probe::replacement(
            db,
            &part.video_id,
            &part.cid,
            &[&uuid],
            obsb_training_feedback::probe::Author::Admin(operator),
            None,
        )?;
    }
    delete_ai_for_part(db, part)?;
    Ok(Change {
        audit: Audit::new(
            "create_segment",
            uuid,
            format!("{}/{}", part.video_id, part.cid),
        ),
        scope: part.clone().into(),
    })
}

fn part_for(db: &Connection, source: Source, uuid: &str) -> Result<VideoPart, ApiError> {
    validate_uuid(uuid)?;
    db.query_row(
        &format!(
            "SELECT video_id, cid FROM {} WHERE uuid = ?1",
            source.table()
        ),
        [uuid],
        |row| {
            Ok(VideoPart {
                video_id: row.get(0)?,
                cid: row.get(1)?,
            })
        },
    )
    .optional()?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "segment not found"))
}

fn update(
    db: &Connection,
    uuid: &str,
    source: Source,
    fields: &Fields,
) -> Result<Change, ApiError> {
    fields.validate()?;
    let part = part_for(db, source, uuid)?;
    match source {
        Source::Human => update_human(db, &part, uuid, fields)?,
        Source::Ai => update_ai(db, uuid, fields)?,
    }
    Ok(Change {
        audit: Audit::new("update_segment", uuid, source.table()),
        scope: part.into(),
    })
}

fn update_human(
    db: &Connection,
    part: &VideoPart,
    uuid: &str,
    fields: &Fields,
) -> Result<(), ApiError> {
    let (category, original, action, pending_or_rejected): (String, String, String, bool) = db
        .query_row(
            "SELECT category, original_category, action_type,
                EXISTS (SELECT 1 FROM credential_segments WHERE segment_uuid = s.uuid
                        AND review_state IN ('pending', 'rejected'))
         FROM segments s WHERE uuid = ?1",
            [uuid],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    let category_changed =
        category != fields.category.name() || action != fields.action_type.name();
    let original = if category_changed {
        fields.category.name()
    } else {
        &original
    };
    let hidden = fields.hidden || pending_or_rejected;
    if !hidden {
        unique_human(db, part, fields, original, Some(uuid))?;
    }
    db.execute(
        "UPDATE segments SET start_time = ?2, end_time = ?3, video_duration = ?4, category = ?5,
          original_category = ?6, action_type = ?7, locked = ?8, hidden = ?9 WHERE uuid = ?1",
        params![
            uuid,
            fields.segment[0],
            fields.segment[1],
            fields.video_duration,
            fields.category.name(),
            original,
            fields.action_type.name(),
            fields.locked,
            hidden
        ],
    )?;
    if category_changed {
        db.execute("DELETE FROM category_votes WHERE segment_uuid = ?1", [uuid])?;
    }
    Ok(())
}

fn update_ai(db: &Connection, uuid: &str, fields: &Fields) -> Result<(), ApiError> {
    if fields.action_type.name() != "skip" || fields.locked || fields.hidden {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "AI segments use skip and have no visibility or lock flags",
        ));
    }
    let category = fields.category.name();
    let changed = db.execute(
        "UPDATE ai_segments SET category = ?2 WHERE uuid = ?1 AND category <> ?2",
        params![uuid, category],
    )?;
    if changed != 0 {
        db.execute(
            "INSERT INTO ai_category_baselines (segment_uuid, category) VALUES (?1, ?2)
             ON CONFLICT (segment_uuid) DO UPDATE SET category = excluded.category",
            params![uuid, category],
        )?;
        db.execute(
            "DELETE FROM ai_category_votes WHERE segment_uuid = ?1",
            [uuid],
        )?;
    }
    db.execute(
        "UPDATE ai_segments SET start_time = ?2, end_time = ?3, video_duration = ?4 WHERE uuid = ?1",
        params![uuid, fields.segment[0], fields.segment[1], fields.video_duration],
    )?;
    Ok(())
}

fn delete(db: &Connection, uuid: &str, source: Source) -> Result<Change, ApiError> {
    let part = part_for(db, source, uuid)?;
    db.execute(
        &format!("DELETE FROM {} WHERE uuid = ?1", source.table()),
        [uuid],
    )?;
    db.execute(
        "DELETE FROM credential_events WHERE target_uuid = ?1
         AND NOT EXISTS (SELECT 1 FROM segments WHERE uuid = ?1)
         AND NOT EXISTS (SELECT 1 FROM ai_segments WHERE uuid = ?1)",
        [uuid],
    )?;
    Ok(Change {
        audit: Audit::new("delete_segment", uuid, source.table()),
        scope: part.into(),
    })
}

fn delete_ai_for_part(db: &Connection, part: &VideoPart) -> Result<(), ApiError> {
    db.execute(
        "DELETE FROM credential_events WHERE target_uuid IN (
             SELECT uuid FROM ai_segments WHERE video_id = ?1 AND cid = ?2
         ) AND NOT EXISTS (SELECT 1 FROM segments WHERE uuid = credential_events.target_uuid)",
        params![part.video_id, part.cid],
    )?;
    db.execute(
        "DELETE FROM ai_segments WHERE video_id = ?1 AND cid = ?2",
        params![part.video_id, part.cid],
    )?;
    Ok(())
}

fn purge(db: &Connection, scope: &Scope, ai_only: bool) -> Result<Change, ApiError> {
    validate_scope(Some(&scope.video_id), scope.cid.as_deref())?;
    let params = params![scope.video_id, scope.cid, ai_only];
    db.execute(
        "DELETE FROM credential_events WHERE target_uuid IN (
             SELECT uuid FROM segments WHERE NOT ?3 AND video_id = ?1 AND (?2 IS NULL OR cid = ?2)
             UNION ALL
             SELECT uuid FROM ai_segments WHERE video_id = ?1 AND (?2 IS NULL OR cid = ?2)
         )
         AND NOT EXISTS (SELECT 1 FROM segments WHERE uuid = credential_events.target_uuid
                     AND (?3 OR video_id <> ?1 OR (?2 IS NOT NULL AND cid <> ?2)))
         AND NOT EXISTS (SELECT 1 FROM ai_segments WHERE uuid = credential_events.target_uuid
                     AND (video_id <> ?1 OR (?2 IS NOT NULL AND cid <> ?2)))",
        params,
    )?;
    let human = db.execute(
        "DELETE FROM segments WHERE video_id = ?1 AND (?2 IS NULL OR cid = ?2) AND NOT ?3",
        params,
    )?;
    let ai = db.execute(
        "DELETE FROM ai_segments WHERE video_id = ?1 AND (?2 IS NULL OR cid = ?2)",
        params![scope.video_id, scope.cid],
    )?;
    let analysis = db.execute(
        "DELETE FROM ai_analyses WHERE video_id = ?1 AND (?2 IS NULL OR cid = ?2)",
        params![scope.video_id, scope.cid],
    )?;
    require_match(human + ai + analysis, "no records matched this scope")?;
    let target = match &scope.cid {
        Some(cid) => format!("{}/{cid}", scope.video_id),
        None => scope.video_id.clone(),
    };
    Ok(Change {
        audit: Audit::new(
            "purge_records",
            target,
            format!("人工 {human}，AI 片段 {ai}，AI 分析 {analysis}"),
        ),
        scope: scope.clone(),
    })
}
