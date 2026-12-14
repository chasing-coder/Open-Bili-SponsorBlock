mod dashboard;
mod records;
mod totp;

pub(crate) use dashboard::{Config, router};

use std::{error::Error, ffi::OsString, fs::File, io::Read, time::Duration};

use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::{api::ApiError, policy, settings::ConfigFile};

const MAX_SCRIPT_BYTES: usize = 64 * 1024;
const DEFAULT_POLICY_ID: i64 = 1;

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    PutPolicy {
        name: String,
        script: String,
    },
    ActivatePolicy {
        name: String,
        version: i64,
    },
    AssignPolicy {
        user: i64,
        name: String,
    },
    DeletePolicy {
        name: String,
    },
    Flag {
        user: i64,
        flag: String,
        seconds: u64,
    },
    Unflag {
        user: i64,
        flag: String,
    },
    Block {
        user: i64,
        blocked: bool,
    },
    Review {
        uuid: String,
        approve: bool,
    },
}

enum Operator<'a> {
    Cli,
    Web(&'a str),
}

impl Operator<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Cli => "local",
            Self::Web(name) => name,
        }
    }
}

#[derive(Serialize)]
struct Audit {
    action: &'static str,
    target: String,
    detail: String,
}

impl Audit {
    fn new(action: &'static str, target: impl ToString, detail: impl ToString) -> Self {
        Self {
            action,
            target: target.to_string(),
            detail: detail.to_string(),
        }
    }

    fn record(&self, db: &Connection, operator: Operator<'_>) -> Result<(), ApiError> {
        let channel = match operator {
            Operator::Cli => "cli",
            Operator::Web(_) => "web",
        };
        db.execute(
            "INSERT INTO admin_audit (operator, channel, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![operator.name(), channel, self.action, self.target, self.detail],
        )?;
        Ok(())
    }
}

pub fn run(file: &ConfigFile, arguments: &[OsString]) -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = arguments
        .iter()
        .map(|argument| argument.to_str().unwrap_or_default())
        .collect();
    if let ["totp-new", name] = args.as_slice() {
        return totp::enroll(name);
    }
    if let ["setup", name] = args.as_slice() {
        return totp::setup(file, name);
    }
    let options = file.load()?;
    let mut db = Connection::open(options.database_path(file))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(include_str!("../schema.sql"))?;
    obsb_training_feedback::probe::install(&db)?;
    let action = match args.as_slice() {
        ["policy", "put", name, _] => {
            let mut script = String::new();
            File::open(&arguments[3])?
                .take((MAX_SCRIPT_BYTES + 1) as u64)
                .read_to_string(&mut script)?;
            Action::PutPolicy { name: (*name).into(), script }
        }
        ["policy", "activate", name, version] => Action::ActivatePolicy {
            name: (*name).into(), version: version.parse()?,
        },
        ["policy", "assign", user, name] => Action::AssignPolicy {
            user: user.parse()?, name: (*name).into(),
        },
        ["policy", "delete", name] => Action::DeletePolicy { name: (*name).into() },
        ["flag", user, flag, seconds] => Action::Flag {
            user: user.parse()?, flag: (*flag).into(), seconds: seconds.parse()?,
        },
        ["unflag", user, flag] => Action::Unflag {
            user: user.parse()?, flag: (*flag).into(),
        },
        ["block", user, blocked] => Action::Block {
            user: user.parse()?, blocked: blocked.parse()?,
        },
        ["pending"] => {
            println!("UUID BV CID START END CATEGORY USER CREDENTIAL");
            for row in pending(&db)? {
                println!("{} {} {} {} {} {} {} {}", row.uuid, row.bv, row.cid,
                    row.start, row.end, row.category, row.user, row.credential);
            }
            return Ok(());
        }
        ["review", uuid, decision @ ("approve" | "reject")] => Action::Review {
            uuid: (*uuid).into(), approve: *decision == "approve",
        },
        _ => return Err("usage: admin setup <name> | totp-new <name> | policy put <name> <file> | policy activate <name> <version> | policy assign <user> <name> | policy delete <name> | flag <user> <flag> <seconds> | unflag <user> <flag> | block <user> <true|false> | pending | review <uuid> <approve|reject>".into()),
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let audit = execute(&tx, &action, Operator::Cli)?;
    tx.commit()?;
    if matches!(action, Action::Review { approve: true, .. })
        && let Err(error) = flush_training_feedback(&mut db, options.training_feedback_path(file))
    {
        eprintln!("training feedback will be retried by the service: {error}");
    }
    if let Action::PutPolicy { name, .. } = action {
        println!("Activated {name} version {}", audit.detail);
    }
    Ok(())
}

fn flush_training_feedback(db: &mut Connection, path: std::path::PathBuf) -> rusqlite::Result<()> {
    let batch = obsb_training_feedback::probe::pending(db)?;
    if !batch.is_empty() {
        let ids = obsb_training_feedback::Store::new(path).accept(batch)?;
        obsb_training_feedback::probe::acknowledge(db, &ids)?;
    }
    Ok(())
}

fn execute(db: &Connection, action: &Action, operator: Operator<'_>) -> Result<Audit, ApiError> {
    let result = match action {
        Action::PutPolicy { name, script } => put(db, name, script)?,
        Action::ActivatePolicy { name, version } => {
            let changed = db.execute(
                "UPDATE policy_templates SET active_version = ?2 WHERE name = ?1 AND EXISTS (
                    SELECT 1 FROM policy_versions WHERE template_id = policy_templates.id AND version = ?2
                )", params![name, version],
            )?;
            require_match(changed, "policy version not found")?;
            Audit::new("activate_policy", name, version)
        }
        Action::AssignPolicy { user, name } => {
            let changed = db.execute(
                "UPDATE users SET policy_id = (SELECT id FROM policy_templates WHERE name = ?2)
                 WHERE id = ?1 AND EXISTS (SELECT 1 FROM policy_templates WHERE name = ?2)",
                params![user, name],
            )?;
            require_match(changed, "account or policy not found")?;
            Audit::new("assign_policy", user, name)
        }
        Action::DeletePolicy { name } => delete_policy(db, name)?,
        Action::Flag {
            user,
            flag,
            seconds,
        } => {
            if !valid_identifier(flag) || *seconds > 365 * 86400 {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "invalid flag or lifetime",
                ));
            }
            let changed = db.execute(
                "INSERT INTO user_flags (user_id, flag, expires_at)
                 SELECT id, ?2, CASE WHEN ?3 = 0 THEN NULL ELSE unixepoch() + ?3 END
                 FROM users WHERE id = ?1
                 ON CONFLICT (user_id, flag) DO UPDATE SET expires_at = excluded.expires_at",
                params![user, flag, seconds],
            )?;
            require_match(changed, "account not found")?;
            Audit::new("flag", user, format!("{flag} ({seconds}s)"))
        }
        Action::Unflag { user, flag } => {
            if !valid_identifier(flag) {
                return Err(ApiError(StatusCode::BAD_REQUEST, "invalid flag"));
            }
            db.execute(
                "DELETE FROM user_flags WHERE user_id = ?1 AND flag = ?2",
                params![user, flag],
            )?;
            Audit::new("unflag", user, flag)
        }
        Action::Block { user, blocked } => {
            let changed = db.execute(
                "UPDATE users SET blocked = ?2 WHERE id = ?1",
                params![user, blocked],
            )?;
            require_match(changed, "account not found")?;
            Audit::new("block", user, blocked)
        }
        Action::Review { uuid, approve } => review(db, uuid, *approve, &operator)?,
    };
    result.record(db, operator)?;
    Ok(result)
}

fn require_match(rows: usize, message: &'static str) -> Result<(), ApiError> {
    if rows == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, message));
    }
    Ok(())
}

fn delete_policy(db: &Connection, name: &str) -> Result<Audit, ApiError> {
    let (id, assigned): (i64, bool) = db
        .query_row(
            "SELECT p.id, EXISTS (SELECT 1 FROM users WHERE policy_id = p.id)
         FROM policy_templates p WHERE p.name = ?1",
            [name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "policy not found"))?;
    if id == DEFAULT_POLICY_ID {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "default policy is protected",
        ));
    }
    if assigned {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "policy is assigned to users",
        ));
    }
    let versions = db.execute("DELETE FROM policy_versions WHERE template_id = ?1", [id])?;
    db.execute("DELETE FROM policy_templates WHERE id = ?1", [id])?;
    Ok(Audit::new("delete_policy", name, versions))
}

fn put(db: &Connection, name: &str, script: &str) -> Result<Audit, ApiError> {
    if name.trim().is_empty()
        || name.len() > 60
        || name.chars().any(char::is_control)
        || script.len() > MAX_SCRIPT_BYTES
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid policy name or script size",
        ));
    }
    policy::check_script(script)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid Lua policy"))?;
    db.execute(
        "INSERT INTO policy_templates (name, active_version) VALUES (?1, 1) ON CONFLICT (name) DO NOTHING", [name],
    )?;
    let template: i64 = db.query_row(
        "SELECT id FROM policy_templates WHERE name = ?1",
        [name],
        |row| row.get(0),
    )?;
    let version: i64 = db.query_row(
        "SELECT COALESCE(max(version), 0) + 1 FROM policy_versions WHERE template_id = ?1",
        [template],
        |row| row.get(0),
    )?;
    db.execute(
        "INSERT INTO policy_versions (template_id, version, script) VALUES (?1, ?2, ?3)",
        params![template, version, script],
    )?;
    db.execute(
        "UPDATE policy_templates SET active_version = ?2 WHERE id = ?1",
        params![template, version],
    )?;
    Ok(Audit::new("put_policy", name, version))
}

#[derive(Serialize)]
struct Pending {
    uuid: String,
    bv: String,
    cid: String,
    start: f64,
    end: f64,
    category: String,
    user: i64,
    credential: i64,
}

fn pending(db: &Connection) -> rusqlite::Result<Vec<Pending>> {
    db.prepare_cached(
        "SELECT s.uuid, s.video_id, s.cid, s.start_time, s.end_time, s.category, c.user_id, c.id
         FROM credential_segments cs JOIN segments s ON s.uuid = cs.segment_uuid
         JOIN credentials c ON c.id = cs.credential_id
         WHERE cs.review_state = 'pending' ORDER BY s.rowid LIMIT 200",
    )?
    .query_map([], |row| {
        Ok(Pending {
            uuid: row.get(0)?,
            bv: row.get(1)?,
            cid: row.get(2)?,
            start: row.get(3)?,
            end: row.get(4)?,
            category: row.get(5)?,
            user: row.get(6)?,
            credential: row.get(7)?,
        })
    })?
    .collect()
}

fn review(
    db: &Connection,
    uuid: &str,
    approve: bool,
    operator: &Operator<'_>,
) -> Result<Audit, ApiError> {
    if uuid.is_empty() || uuid.len() > 128 || uuid.chars().any(char::is_control) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid segment UUID"));
    }
    let (bv, cid, state, credential_id): (String, String, String, i64) = db
        .query_row(
            "SELECT s.video_id, s.cid, cs.review_state, cs.credential_id FROM segments s
         JOIN credential_segments cs ON cs.segment_uuid = s.uuid WHERE s.uuid = ?1",
            [uuid],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "submitted segment not found",
        ))?;
    if matches!(operator, Operator::Web(_)) && state != "pending" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "segment has already been reviewed",
        ));
    }
    let decision = if approve { "approved" } else { "rejected" };
    if state != decision {
        db.execute(
            "UPDATE segments SET hidden = ?2 WHERE uuid = ?1",
            params![uuid, !approve],
        )?;
        db.execute(
            "UPDATE credential_segments SET review_state = ?2, verified = ?3 WHERE segment_uuid = ?1",
            params![uuid, decision, approve],
        )?;
        if approve {
            obsb_training_feedback::probe::replacement(
                db,
                &bv,
                &cid,
                &[uuid],
                obsb_training_feedback::probe::Author::Credential(credential_id),
                Some(operator.name()),
            )?;
            db.execute(
                "DELETE FROM ai_segments WHERE video_id = ?1 AND cid = ?2",
                params![bv, cid],
            )?;
        }
        db.execute(
            "UPDATE public_revision SET revision = revision + 1 WHERE id = 1",
            [],
        )?;
    }
    Ok(Audit::new("review", uuid, decision))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_a_policy_requires_an_unused_custom_template() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute_batch(include_str!("../schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO policy_templates VALUES (2, 'custom', 2);
             INSERT INTO policy_versions VALUES (2, 1, 'return {}'), (2, 2, 'return {}');
             INSERT INTO users (id, display_name, policy_id) VALUES (10, 'tester', 2);",
        )
        .unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let remove = |name: &str| {
            execute(
                &tx,
                &Action::DeletePolicy { name: name.into() },
                Operator::Cli,
            )
        };
        assert!(matches!(
            remove("default"),
            Err(ApiError(
                StatusCode::CONFLICT,
                "default policy is protected"
            ))
        ));
        assert!(matches!(
            remove("custom"),
            Err(ApiError(
                StatusCode::CONFLICT,
                "policy is assigned to users"
            ))
        ));
        let count = |sql| tx.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(
            count("SELECT count(*) FROM policy_versions WHERE template_id = 2"),
            2
        );
        tx.execute("UPDATE users SET policy_id = 1 WHERE id = 10", [])
            .unwrap();
        let audit = remove("custom").unwrap();
        assert_eq!(audit.detail, "2");
        assert_eq!(
            count("SELECT count(*) FROM policy_templates WHERE id = 2"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM policy_versions WHERE template_id = 2"),
            0
        );
        assert_eq!(
            count(
                "SELECT count(*) FROM admin_audit WHERE action = 'delete_policy' AND target = 'custom'"
            ),
            1
        );
        tx.commit().unwrap();
    }
}
