//! `/v1/rules`: managing rules, trying them out, and answering those that ask first.

use crate::{
    ACTIONS, Host, Tasks,
    rules::{RuleDraft, RuleRun, SAME, Stored, TRIGGERS, find_trigger, same_fields, would_have},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::collections::HashMap;

type App<H> = State<Tasks<H>>;
type Answer = Reply<Json<Value>>;

pub(crate) fn routes<H: Host>() -> Router<Tasks<H>> {
    Router::new()
        .route("/v1/rules", get(list::<H>).post(create::<H>))
        .route("/v1/rules/choices", get(choices::<H>))
        .route("/v1/rules/preview", post(preview::<H>))
        .route("/v1/rules/waiting", get(waiting::<H>))
        .route(
            "/v1/rules/{id}",
            get(show::<H>).put(change::<H>).delete(remove::<H>),
        )
        .route("/v1/rules/{id}/runs", get(runs::<H>))
        .route("/v1/rules/runs/{run}/{answer}", post(answer::<H>))
}

fn stale() -> Fault {
    Fault::conflict("The rule changed meanwhile. Reload and try again")
}

fn shown(rule: &Stored, last: Option<&RuleRun>) -> Value {
    json!({"id":rule.id,"revision":rule.revision,"name":rule.name,"enabled":rule.enabled,"failures":rule.failures,
        "rule":serde_json::from_str::<Value>(&rule.document).unwrap_or_default(),
        "last_run":last.map(|r| r.shown(&rule.name))})
}

impl<H: Host> Tasks<H> {
    async fn rule(&self, id: &str) -> Reply<Stored> {
        sqlx::query_as("SELECT * FROM rules WHERE id=?")
            .bind(id)
            .fetch_optional(&self.db)
            .await?
            .ok_or_else(Fault::missing)
    }

    async fn save_rule(&self, id: Option<&str>, draft: RuleDraft) -> Reply<Stored> {
        let name = draft.name.trim();
        if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
            return Err(Fault::invalid(
                "Give the rule a name of at most 80 characters",
            ));
        }
        let old = match id {
            Some(id) => Some(self.rule(id).await?),
            None => None,
        };
        let kept = old
            .as_ref()
            .and_then(|o| serde_json::from_str(&o.document).ok());
        let rule = self.check_rule(draft.rule, kept.as_ref()).await?;
        let document = serde_json::to_string(&rule).map_err(|_| Fault::internal())?;
        let Some(old) = old else {
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM rules")
                .fetch_one(&self.db)
                .await?;
            if count >= 100 {
                return Err(Fault::conflict("There can be at most 100 rules"));
            }
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO rules(id,name,enabled,document) VALUES(?,?,?,?)")
                .bind(&id)
                .bind(name)
                .bind(draft.enabled)
                .bind(document)
                .execute(&self.db)
                .await?;
            return self.rule(&id).await;
        };
        let changed = sqlx::query("UPDATE rules SET revision=revision+1,failures=0,name=?,enabled=?,document=? WHERE id=? AND revision=?")
            .bind(name).bind(draft.enabled).bind(document).bind(&old.id).bind(draft.revision)
            .execute(&self.db).await?;
        if changed.rows_affected() == 0 {
            return Err(stale());
        }
        // A changed rule starts anew.
        crate::lock(&self.watch).forget(&old.id);
        self.rule(&old.id).await
    }

    async fn last_rule_run(&self, id: &str) -> Reply<Option<RuleRun>> {
        Ok(
            sqlx::query_as("SELECT * FROM rule_runs WHERE rule_id=? ORDER BY id DESC LIMIT 1")
                .bind(id)
                .fetch_optional(&self.db)
                .await?,
        )
    }
}

async fn choices<H: Host>(State(tasks): App<H>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let (subjects, targets) = (tasks.host.facts().await?, tasks.host.targets().await?);
    let same: Vec<_> = SAME
        .iter()
        .map(
            |(id, title)| json!({"id":id,"title":title,"target":"server","fields":same_fields(id)}),
        )
        .collect();
    Ok(Json(
        json!({"triggers":TRIGGERS,"subjects":subjects,"same":same,
        "actions":ACTIONS,"targets":targets}),
    ))
}

async fn list<H: Host>(State(tasks): App<H>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let last: Vec<RuleRun> = sqlx::query_as(
        "SELECT * FROM rule_runs WHERE id IN (SELECT max(id) FROM rule_runs GROUP BY rule_id)",
    )
    .fetch_all(&tasks.db)
    .await?;
    let items: Vec<_> = tasks
        .stored_rules()
        .await?
        .iter()
        .map(|r| shown(r, last.iter().find(|l| l.rule_id == r.id)))
        .collect();
    Ok(Json(json!({"items":items,"next_after":null})))
}

async fn show<H: Host>(State(tasks): App<H>, Path(id): Path<String>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let rule = tasks.rule(&id).await?;
    Ok(Json(shown(&rule, tasks.last_rule_run(&id).await?.as_ref())))
}

async fn create<H: Host>(
    State(tasks): App<H>,
    headers: HeaderMap,
    Json(draft): Json<RuleDraft>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = tasks.identity.admin(&headers).await?;
    let rule = tasks.save_rule(None, draft).await?;
    tasks.record(&actor, "rules.create", &rule.id).await?;
    Ok((StatusCode::CREATED, Json(shown(&rule, None))))
}

async fn change<H: Host>(
    State(tasks): App<H>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(draft): Json<RuleDraft>,
) -> Answer {
    let actor = tasks.identity.admin(&headers).await?;
    let rule = tasks.save_rule(Some(&id), draft).await?;
    tasks.record(&actor, "rules.edit", &id).await?;
    Ok(Json(shown(&rule, tasks.last_rule_run(&id).await?.as_ref())))
}

async fn remove<H: Host>(
    State(tasks): App<H>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<StatusCode> {
    let actor = tasks.identity.admin(&headers).await?;
    let rule = tasks.rule(&id).await?;
    if query.get("revision").and_then(|r| r.parse().ok()) != Some(rule.revision) {
        return Err(stale());
    }
    sqlx::query("DELETE FROM rules WHERE id=?")
        .bind(&id)
        .execute(&tasks.db)
        .await?;
    crate::lock(&tasks.watch).forget(&id);
    tasks.record(&actor, "rules.delete", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn runs<H: Host>(State(tasks): App<H>, Path(id): Path<String>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let rule = tasks.rule(&id).await?;
    let runs: Vec<RuleRun> = sqlx::query_as(
        "SELECT r.id,r.rule_id,r.at,r.finished_at,r.subject,r.happened,r.machine_id,r.action,r.target,r.target_name,
            r.input,r.state,r.message,coalesce(o.username,r.actor) AS actor
         FROM rule_runs r LEFT JOIN operators o ON o.id=r.actor WHERE r.rule_id=? ORDER BY r.id DESC LIMIT 100",
    )
    .bind(&id)
    .fetch_all(&tasks.db)
    .await?;
    let items: Vec<_> = runs.iter().map(|r| r.shown(&rule.name)).collect();
    Ok(Json(json!({"items":items,"next_after":null})))
}

/// What waits for an answer, from all rules.
async fn waiting<H: Host>(State(tasks): App<H>, headers: HeaderMap) -> Answer {
    tasks.identity.admin(&headers).await?;
    let rules = tasks.stored_rules().await?;
    let runs: Vec<RuleRun> =
        sqlx::query_as("SELECT * FROM rule_runs WHERE state='waiting' ORDER BY id")
            .fetch_all(&tasks.db)
            .await?;
    let items: Vec<_> = runs
        .iter()
        .map(|run| {
            let name = rules.iter().find(|r| r.id == run.rule_id);
            run.shown(name.map_or("", |r| &r.name))
        })
        .collect();
    Ok(Json(json!({"items":items,"next_after":null})))
}

async fn answer<H: Host>(
    State(tasks): App<H>,
    Path((run, answer)): Path<(i64, String)>,
    headers: HeaderMap,
) -> Answer {
    let actor = tasks.identity.admin(&headers).await?;
    let state = match answer.as_str() {
        "approve" => "running",
        "decline" => "declined",
        _ => return Err(Fault::missing()),
    };
    // Only one of two answers at once counts.
    let run: RuleRun = sqlx::query_as(
        "UPDATE rule_runs SET state=?,actor=?,finished_at=CASE ? WHEN 'declined' THEN unixepoch() END
         WHERE id=? AND state='waiting' RETURNING *",
    )
    .bind(state)
    .bind(&actor)
    .bind(state)
    .bind(run)
    .fetch_optional(&tasks.db)
    .await?
    .ok_or_else(|| Fault::conflict("This was answered already, or it is too late"))?;
    tasks
        .record(&actor, &format!("rules.{answer}"), &run.rule_id)
        .await?;
    let shown = run.shown("");
    if state == "running" {
        tasks.carry_out(run);
    }
    Ok(Json(shown))
}

/// When a rule would have applied lately, as far as there are records.
async fn preview<H: Host>(
    State(tasks): App<H>,
    headers: HeaderMap,
    Json(draft): Json<RuleDraft>,
) -> Answer {
    tasks.identity.admin(&headers).await?;
    let rule = tasks.check_rule(draft.rule, None).await?;
    let trigger = find_trigger(&rule.trigger).ok_or_else(Fault::internal)?;
    let mut items: Vec<(i64, String)> = Vec::new();
    let mut known = false;
    let facts = tasks.host.facts().await?;
    let about: Vec<_> = facts
        .iter()
        .filter(|f| f.kind == trigger.subject)
        .filter(|f| rule.subject.as_ref().is_none_or(|s| *s == f.id))
        .collect();
    for fact in &about {
        let Some(past) = tasks.host.past(&rule.trigger, fact).await? else {
            continue;
        };
        known = true;
        items.extend(
            would_have(&rule, &past)
                .into_iter()
                .map(|at| (at, fact.name.clone())),
        );
    }
    if trigger.minutes.is_none()
        && let Some(times) = tasks.host.reported(&rule.trigger).await?
    {
        known = true;
        items.extend(times);
    }
    items.sort();
    let items: Vec<_> = items
        .into_iter()
        .map(|(at, name)| json!({"at":at,"name":name}))
        .collect();
    Ok(Json(json!({"known":known,"items":items})))
}
