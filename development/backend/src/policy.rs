use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use mlua::{
    HookTriggers, Lua, LuaOptions, LuaSerdeExt, StdLib, UserData, UserDataFields, Value, VmState,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{api::ApiError, db::Db, model::VideoPart};

#[derive(Clone)]
pub struct Engine {
    db: Db,
    queue_depth: Arc<AtomicUsize>,
}

#[derive(Clone, Copy, Default)]
struct SystemFacts {
    queue_depth: usize,
}

impl UserData for SystemFacts {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("queue_depth", |_, facts| Ok(facts.queue_depth));
        fields.add_field_method_get("load_level", |_, facts| {
            Ok(match facts.queue_depth {
                0..=5 => "low",
                6..=20 => "normal",
                _ => "high",
            })
        });
    }
}

#[derive(Clone, Copy, Deserialize)]
pub struct VideoFacts {
    pub duration: f64,
    pub has_subtitle: bool,
}

struct VideoContext(Option<VideoFacts>);

impl UserData for VideoContext {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("duration", |_, facts| {
            Ok(facts.0.map(|video| video.duration))
        });
        fields.add_field_method_get("has_subtitle", |_, facts| {
            Ok(facts.0.map(|video| video.has_subtitle))
        });
    }
}

#[derive(Clone, Copy)]
pub struct Policy {
    template: i64,
    version: i64,
    pub parallel: usize,
    pub pending: usize,
    pub daily_jobs: u32,
    pub spent_jobs: u32,
    pub weight: f64,
    pub submit: bool,
    pub review: bool,
    hide_percent: u8,
}

#[derive(Default, Serialize)]
struct Facts {
    user_id: i64,
    verified_contributions: i64,
    flags: std::collections::BTreeMap<String, bool>,
}

#[derive(Clone, Copy, Default)]
struct Context {
    system: SystemFacts,
    video: Option<VideoFacts>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    priority: u32,
    parallel: Option<usize>,
    pending: Option<usize>,
    daily_jobs: Option<u32>,
    weight: Option<f64>,
    submit: Option<bool>,
    review: Option<bool>,
    hide_percent: Option<u8>,
}

impl Policy {
    pub fn mask(self, user: i64, part: &VideoPart) -> bool {
        if self.hide_percent == 0 {
            return false;
        }
        let mut hash = Sha256::new();
        for number in [user, self.template, self.version] {
            hash.update(number.to_le_bytes());
        }
        hash.update(part.video_id.as_bytes());
        hash.update([0]);
        hash.update(part.cid.as_bytes());
        let sample = u32::from_le_bytes(hash.finalize()[..4].try_into().expect("four hash bytes"));
        sample % 100 < u32::from(self.hide_percent)
    }
}

impl Engine {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            queue_depth: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn set_queue_depth(&self, depth: usize) {
        self.queue_depth.store(depth, Ordering::Relaxed);
    }

    pub async fn resolve(&self, user: i64, video: Option<VideoFacts>) -> Result<Policy, ApiError> {
        let engine = self.clone();
        self.db
            .read(move |connection| engine.current(connection, user, video))
            .await
    }

    pub fn current(
        &self,
        db: &Connection,
        user: i64,
        video: Option<VideoFacts>,
    ) -> Result<Policy, ApiError> {
        let context = Context {
            system: SystemFacts {
                queue_depth: self.queue_depth.load(Ordering::Relaxed),
            },
            video,
        };
        current(db, user, context)
    }
}

fn current(db: &Connection, user: i64, context: Context) -> Result<Policy, ApiError> {
    let (template, version, script, blocked): (i64, i64, String, bool) = db
        .prepare_cached(
            "SELECT p.id, p.active_version, v.script, u.blocked FROM users u
         JOIN policy_templates p ON p.id = u.policy_id
         JOIN policy_versions v ON v.template_id = p.id AND v.version = p.active_version
         WHERE u.id = ?1",
        )?
        .query_row([user], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    if blocked {
        return Ok(restricted(template, version));
    }
    // A single account receives one contribution credit for each independently approved part.
    let verified_contributions = db
        .prepare_cached(
            "SELECT count(*) FROM (
             SELECT s.video_id, s.cid FROM credentials c
             JOIN credential_segments cs ON cs.credential_id = c.id AND cs.verified = 1
             JOIN segments s ON s.uuid = cs.segment_uuid
             WHERE c.user_id = ?1 AND s.hidden = 0 AND s.shadow_hidden = 0 AND s.votes > -2
             GROUP BY s.video_id, s.cid
         )",
        )?
        .query_row([user], |row| row.get(0))?;
    let mut flags = db.prepare_cached(
        "SELECT flag FROM user_flags WHERE user_id = ?1 AND (expires_at IS NULL OR expires_at > unixepoch())",
    )?;
    let flags = flags
        .query_map([user], |row| Ok((row.get(0)?, true)))?
        .collect::<rusqlite::Result<_>>()?;
    let facts = Facts {
        user_id: user,
        verified_contributions,
        flags,
    };
    let mut policy =
        evaluate(template, version, &script, &facts, context).unwrap_or_else(|error| {
            eprintln!("policy {template}/{version} failed: {error}");
            restricted(template, version)
        });
    policy.spent_jobs = db
        .prepare_cached(
            "SELECT COALESCE((SELECT jobs FROM ai_usage WHERE user_id = ?1 AND day = unixepoch()/86400), 0)",
        )?
        .query_row([user], |row| row.get(0))?;
    Ok(policy)
}

pub fn reserve_job(db: &Connection, user: i64, limit: u32) -> rusqlite::Result<bool> {
    if limit == 0 {
        return Ok(false);
    }
    let changed = db
        .prepare_cached(
            "INSERT INTO ai_usage (user_id, day, jobs) VALUES (?1, unixepoch()/86400, 1)
         ON CONFLICT (user_id, day) DO UPDATE SET jobs = jobs + 1 WHERE jobs < ?2",
        )?
        .execute(params![user, limit])?;
    Ok(changed == 1)
}

pub fn check_script(script: &str) -> mlua::Result<()> {
    evaluate(0, 0, script, &Facts::default(), Context::default()).map(|_| ())
}

fn evaluate(
    template: i64,
    version: i64,
    script: &str,
    facts: &Facts,
    context: Context,
) -> mlua::Result<Policy> {
    let lua = Lua::new_with(
        StdLib::TABLE | StdLib::STRING | StdLib::MATH,
        LuaOptions::default(),
    )?;
    lua.set_memory_limit(512 * 1024)?;
    let steps = Cell::new(0);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(1_000),
        move |_, _| {
            steps.set(steps.get() + 1);
            if steps.get() >= 20 {
                return Err(mlua::Error::RuntimeError(
                    "instruction budget exceeded".into(),
                ));
            }
            Ok(VmState::Continue)
        },
    )?;
    let globals = lua.globals();
    for name in [
        "load",
        "loadfile",
        "dofile",
        "collectgarbage",
        "print",
        "warn",
        "pcall",
        "xpcall",
        "require",
        "package",
        "debug",
        "os",
        "io",
        "coroutine",
    ] {
        globals.set(name, Value::Nil)?;
    }
    let math: mlua::Table = globals.get("math")?;
    math.set("random", Value::Nil)?;
    math.set("randomseed", Value::Nil)?;
    let Value::Table(values): Value = lua.to_value(facts)? else {
        return Err(mlua::Error::RuntimeError("invalid policy facts".into()));
    };
    values.set("system", context.system)?;
    values.set("video", VideoContext(context.video))?;
    globals.set("facts", values)?;
    let value: Value = lua.load(script).set_name("account policy").eval()?;
    let mut rules: Vec<Rule> = lua.from_value(value)?;
    if rules.len() > 64
        || rules.iter().any(|rule| {
            rule.weight
                .is_some_and(|weight| !weight.is_finite() || weight <= 0.0)
        })
    {
        return Err(mlua::Error::RuntimeError(
            "invalid rules or queue weight".into(),
        ));
    }
    rules.sort_by_key(|rule| rule.priority);
    Ok(Policy {
        template,
        version,
        parallel: rules.iter().find_map(|r| r.parallel).unwrap_or(2).min(8),
        pending: rules.iter().find_map(|r| r.pending).unwrap_or(2).min(8),
        daily_jobs: rules
            .iter()
            .find_map(|r| r.daily_jobs)
            .unwrap_or(8)
            .min(1000),
        spent_jobs: 0,
        weight: rules
            .iter()
            .find_map(|r| r.weight)
            .unwrap_or(1.0)
            .clamp(0.001, 20.0),
        submit: rules.iter().find_map(|r| r.submit).unwrap_or(true),
        review: rules.iter().find_map(|r| r.review).unwrap_or(false),
        hide_percent: rules
            .iter()
            .find_map(|r| r.hide_percent)
            .unwrap_or(0)
            .min(100),
    })
}

fn restricted(template: i64, version: i64) -> Policy {
    Policy {
        template,
        version,
        parallel: 1,
        pending: 0,
        daily_jobs: 0,
        spent_jobs: 0,
        weight: 1.0,
        submit: false,
        review: true,
        hide_percent: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_priority_values_cannot_replace_stricter_fields() {
        let mut facts = Facts {
            verified_contributions: 12,
            ..Facts::default()
        };
        facts.flags.insert("restricted".into(), true);
        let policy = evaluate(
            1,
            1,
            include_str!("../../examples/policy.example.lua"),
            &facts,
            Context::default(),
        )
        .unwrap();
        assert_eq!(policy.weight, 0.03);
        assert_eq!(policy.daily_jobs, 1);
        assert_eq!(policy.hide_percent, 30);
        assert!(policy.review);
        assert_eq!(policy.parallel, 2);
    }

    #[test]
    fn submission_policy_uses_the_first_explicit_rule() {
        let default = evaluate(1, 1, "return {}", &Facts::default(), Context::default()).unwrap();
        assert!(default.submit);

        let script = "return {{priority = 20, submit = true}, {priority = 10, submit = false}}";
        let policy = evaluate(1, 1, script, &Facts::default(), Context::default()).unwrap();
        assert!(!policy.submit);
    }

    #[test]
    fn policy_execution_is_bounded() {
        assert!(check_script("while true do end").is_err());
        assert!(check_script("return require('os')").is_err());
        assert!(check_script("return string.rep('a', 1048576)").is_err());
    }

    #[test]
    fn system_and_video_facts_are_available_to_policy_rules() {
        let script = r#"
            local rules = {}
            if facts.system.queue_depth > 20 and facts.system.load_level == "high" then
                table.insert(rules, {priority = 10, pending = 0})
            end
            if (facts.video.duration or 0) > 2400 and facts.video.has_subtitle == false then
                table.insert(rules, {priority = 20, daily_jobs = 3, weight = 0.5})
            end
            return rules
        "#;
        let facts = Facts::default();
        let baseline = evaluate(1, 1, script, &facts, Context::default()).unwrap();
        assert_eq!(baseline.daily_jobs, 8);
        assert_eq!(baseline.pending, 2);
        let context = Context {
            system: SystemFacts { queue_depth: 21 },
            video: Some(VideoFacts {
                duration: 2500.0,
                has_subtitle: false,
            }),
        };
        let policy = evaluate(1, 1, script, &facts, context).unwrap();
        assert_eq!(policy.pending, 0);
        assert_eq!(policy.daily_jobs, 3);
        assert_eq!(policy.weight, 0.5);
        assert!(check_script("facts.system.queue_depth = 0; return {}").is_err());
        assert!(check_script("facts.video.duration = 1; return {}").is_err());
    }
}
