//! Write side of the `/v1/web` adapter used by apps/web.
//!
//! Every handler is tenant-scoped: the tenant comes from the verified session
//! (TenantContext), never from the request body, and every statement filters on
//! `tenant_id=$1`. Cross-tenant ids come back as 404, not 403, so the adapter
//! does not leak whether another tenant's post exists.
//!
//! State changes are recorded in `audit_log` (old state, new state, time) so a
//! decision can be undone exactly once. `post_versions` is append-only (the DB
//! rejects UPDATE/DELETE), so edits insert a new version and bump
//! `posts.current_version`. Deletes are soft (`posts.deleted_at`) so Undo can
//! restore the same row with the same id.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, patch, post},
    Json, Router,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use sqlx::{postgres::PgRow, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{auth::TenantContext, AppState};

const MAX_TITLE: usize = 200;
const MAX_BODY: usize = 5000;
const MAX_NOTE: usize = 2000;
const MAX_HASHTAGS: usize = 30;
const KNOWN_PLATFORMS: [&str; 5] = ["ig", "li", "tt", "fb", "yt"];
/// States a post takes report-wide while it waits for a decision.
const DECIDABLE_STATES: [&str; 1] = ["in_review"];

type WebResult<T> = Result<T, Response>;

fn internal() -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"}))).into_response()
}
fn conflict(msg: &str) -> Response {
    (StatusCode::CONFLICT, Json(json!({"error": "conflict", "message": msg}))).into_response()
}
fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error": "forbidden"}))).into_response()
}
fn invalid(msg: &str) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"error": "invalid", "message": msg}))).into_response()
}

fn platform_meta(id: &str) -> (String, String, String) {
    let (badge, bg, name) = match id {
        "ig" => ("IG", "#D62976", "Instagram"),
        "li" => ("in", "#0A66C2", "LinkedIn"),
        "tt" => ("TT", "#111111", "TikTok"),
        "fb" => ("f", "#1877F2", "Facebook"),
        "yt" => ("YT", "#E6002E", "YouTube"),
        _ => ("?", "#5B6660", "Unknown"),
    };
    (badge.to_string(), bg.to_string(), name.to_string())
}

fn provider_of_platform(platform: &str) -> Option<&'static str> {
    match platform {
        "ig" => Some("instagram"),
        "li" => Some("linkedin"),
        "tt" => Some("tiktok"),
        "fb" => Some("facebook"),
        "yt" => Some("youtube"),
        _ => None,
    }
}

fn platform_of_provider(provider: &str) -> String {
    match provider {
        "instagram" => "ig",
        "linkedin" => "li",
        "tiktok" => "tt",
        "facebook" => "fb",
        "youtube" => "yt",
        other => other,
    }
    .to_string()
}

// ---------- row + view models (mirrors web_api.rs) ----------

pub struct PostRow {
    pub id: Uuid,
    pub state: String,
    pub scheduled_for: Option<DateTime<Utc>>,
    pub published_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub current_version: i32,
    pub provider: Option<String>,
    pub content: Value,
}

const SELECT_ONE: &str =
    "SELECT p.id, p.state::text AS state, p.scheduled_for, p.published_at, p.created_at, \
            p.updated_at, p.deleted_at, p.current_version, c.provider, v.content \
     FROM posts p \
     LEFT JOIN post_versions v ON v.tenant_id=p.tenant_id AND v.post_id=p.id AND v.version=p.current_version \
     LEFT JOIN channels c ON c.tenant_id=p.tenant_id AND c.id=p.channel_id \
     WHERE p.tenant_id=$1 AND p.id=$2";

fn row_to_post(r: &PgRow) -> Result<PostRow, sqlx::Error> {
    Ok(PostRow {
        id: r.try_get("id")?,
        state: r.try_get("state")?,
        scheduled_for: r.try_get("scheduled_for").ok().flatten(),
        published_at: r.try_get("published_at").ok().flatten(),
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        deleted_at: r.try_get("deleted_at").ok().flatten(),
        current_version: r.try_get("current_version").unwrap_or(1),
        provider: r.try_get("provider").ok().flatten(),
        content: r.try_get("content").unwrap_or_else(|_| json!({})),
    })
}

async fn load_one(conn: &mut sqlx::PgConnection, tenant: Uuid, id: Uuid) -> Result<Option<PostRow>, sqlx::Error> {
    let row = sqlx::query(SELECT_ONE)
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
    match row {
        Some(r) => Ok(Some(row_to_post(&r)?)),
        None => Ok(None),
    }
}

fn content_str(content: &Value, key: &str) -> String {
    content.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn content_strs(content: &Value, key: &str) -> Vec<String> {
    content
        .get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn platforms_of(content: &Value, provider: Option<&str>) -> Vec<String> {
    let listed = content_strs(content, "platforms");
    if !listed.is_empty() {
        return listed;
    }
    provider.map(|p| vec![platform_of_provider(p)]).unwrap_or_default()
}

fn ui_state(state: &str) -> &'static str {
    match state {
        "in_review" | "changes_requested" | "approved" => "approval",
        "published" => "published",
        "failed" => "failed",
        "publishing" | "reconciling" => "checking",
        "canceled" | "expired" => "paused",
        _ => "scheduled",
    }
}

fn platform_status(platform: &str, state: &str) -> Value {
    let (k, bg, name) = platform_meta(platform);
    let (status, chip_bg, chip_fg, live) = match state {
        "published" => ("Published", "#E3F5EA", "#12A150", true),
        "approval" => ("Awaiting approval", "#FFF1DC", "#8A5A00", false),
        "failed" => ("Failed", "#FDE7E7", "#B42318", false),
        "checking" => ("Checking", "#E8F1FB", "#2E6FB5", false),
        "paused" => ("Paused", "#F1F2F1", "#5B6660", false),
        _ => ("Scheduled", "#E8F1FB", "#2E6FB5", false),
    };
    json!({"id":platform,"k":k,"bg":bg,"name":name,"status":status,"chipBg":chip_bg,"chipFg":chip_fg,"note":"","live":live})
}

fn to_item(p: &PostRow) -> Value {
    let state = ui_state(&p.state);
    let platforms = platforms_of(&p.content, p.provider.as_deref());
    let aspect = content_str(&p.content, "aspectRatio");
    let mut log = vec![json!({"text":"Created","time":p.created_at.to_rfc3339(),"dot":"grey"})];
    if let Some(at) = p.scheduled_for {
        log.push(json!({"text":"Scheduled","time":at.to_rfc3339(),"dot":"blue"}));
    }
    if let Some(at) = p.published_at {
        log.push(json!({"text":"Published","time":at.to_rfc3339(),"dot":"green"}));
    }
    json!({
        "id": p.id.to_string(),
        "title": content_str(&p.content, "title"),
        "caption": content_str(&p.content, "caption"),
        "hashtags": content_strs(&p.content, "hashtags"),
        "aspectRatio": if aspect.is_empty() { "4:5".to_string() } else { aspect },
        "time": p.scheduled_for.or(p.published_at).map(|d| d.format("%H:%M").to_string()).unwrap_or_default(),
        "dateStr": p.scheduled_for.or(p.published_at).map(|d| d.format("%d %b").to_string()).unwrap_or_else(|| p.created_at.format("%d %b").to_string()),
        "scheduledFor": p.scheduled_for.map(|d| d.to_rfc3339()).unwrap_or_default(),
        "state": state,
        "platforms": platforms,
        "platformStatuses": platforms.iter().map(|pf| platform_status(pf, &p.state)).collect::<Vec<_>>(),
        "activityLog": log,
        "publishedAt": p.published_at.map(|d| d.to_rfc3339()),
        "updatedAt": p.updated_at.to_rfc3339(),
    })
}

fn draft_item(p: &PostRow, now: DateTime<Utc>, action: &str) -> Value {
    let caption = content_str(&p.content, "caption");
    let title = content_str(&p.content, "title");
    let state = if caption.trim().is_empty() && title.trim().is_empty() {
        "Idea"
    } else if content_strs(&p.content, "platforms").is_empty() {
        "Needs a photo"
    } else {
        "Ready"
    };
    let pfs = platforms_of(&p.content, p.provider.as_deref())
        .iter()
        .map(|pf| {
            let (k, bg, _) = platform_meta(pf);
            json!({"k": k, "bg": bg})
        })
        .collect::<Vec<_>>();
    let edited = if now.signed_duration_since(p.updated_at).num_seconds() < 60 {
        "Just now".to_string()
    } else {
        sortable_relative(now.signed_duration_since(p.updated_at))
    };
    json!({
        "id": p.id.to_string(),
        "title": title,
        "body": caption,
        "state": state,
        "pfs": pfs,
        "edited": edited,
        "action": action,
        "feedback": p.content.get("feedback").and_then(|f| f.as_str()),
    })
}

fn sortable_relative(delta: Duration) -> String {
    if delta.num_hours() < 1 {
        format!("{}m ago", delta.num_minutes())
    } else if delta.num_days() < 1 {
        format!("{}h ago", delta.num_hours())
    } else {
        format!("{}d ago", delta.num_days())
    }
}

// ---------- request parsing ----------

fn take_string(body: &Value, key: &str) -> Result<Option<String>, Response> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid(&format!("{key} must be a string"))),
    }
}

fn take_strings(body: &Value, key: &str) -> Result<Option<Vec<String>>, Response> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => return Err(invalid(&format!("{key} must be a list of strings"))),
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(invalid(&format!("{key} must be a list of strings"))),
    }
}

fn take_platforms(body: &Value) -> Result<Option<Vec<String>>, Response> {
    let Some(list) = take_strings(body, "platforms")? else {
        return Ok(None);
    };
    let mut out: Vec<String> = Vec::new();
    for p in list {
        if !KNOWN_PLATFORMS.contains(&p.as_str()) {
            return Err(invalid(&format!("unknown platform {p}")));
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(Some(out))
}

fn check_len(name: &str, value: &str, max: usize) -> Result<(), Response> {
    if value.chars().count() > max {
        return Err(invalid(&format!("{name} is longer than {max} characters")));
    }
    Ok(())
}

fn check_hashtags(tags: &[String]) -> Result<(), Response> {
    if tags.len() > MAX_HASHTAGS {
        return Err(invalid(&format!("use at most {MAX_HASHTAGS} hashtags")));
    }
    if let Some(long) = tags.iter().find(|t| t.chars().count() > 50) {
        return Err(invalid(&format!("hashtag too long: {long}")));
    }
    Ok(())
}

// ---------- helpers ----------

async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant: Uuid,
    actor: Uuid,
    action: &str,
    resource_type: &str,
    resource_id: Uuid,
    details: Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO audit_log(tenant_id,actor_id,action,resource_type,resource_id,details) \
         VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(tenant)
    .bind(actor)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(details)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Owners, admins and reviewers decide approvals; editors only submit.
async fn can_decide(pool: &sqlx::PgPool, ctx: &TenantContext) -> Result<bool, sqlx::Error> {
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM tenant_memberships WHERE tenant_id=$1 AND user_id=$2")
            .bind(ctx.tenant_id)
            .bind(ctx.actor_id)
            .fetch_optional(pool)
            .await?;
    Ok(matches!(role.as_deref(), Some("owner") | Some("admin") | Some("reviewer")))
}

/// Position of a post in the posts screen list (drafts excluded, newest first),
/// so Undo can put a rejected post back where it was.
async fn posts_index(conn: &mut sqlx::PgConnection, tenant: Uuid, id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM posts p2 \
         WHERE p2.tenant_id=$1 AND p2.deleted_at IS NULL AND p2.state <> 'draft' \
           AND (p2.updated_at, p2.id) > (SELECT p3.updated_at, p3.id FROM posts p3 WHERE p3.tenant_id=$1 AND p3.id=$2)",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(&mut *conn)
    .await
}

async fn drafts_index(conn: &mut sqlx::PgConnection, tenant: Uuid, id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM posts p2 \
         WHERE p2.tenant_id=$1 AND p2.deleted_at IS NULL AND p2.state IN ('draft','changes_requested') \
           AND (p2.updated_at, p2.id) > (SELECT p3.updated_at, p3.id FROM posts p3 WHERE p3.tenant_id=$1 AND p3.id=$2)",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(&mut *conn)
    .await
}

// ---------- drafts ----------

async fn create_draft(State(s): State<AppState>, ctx: TenantContext, Json(body): Json<Value>) -> WebResult<Json<Value>> {
    let title = take_string(&body, "title")?.unwrap_or_default();
    let caption = match take_string(&body, "body")? {
        Some(b) => b,
        None => take_string(&body, "caption")?.unwrap_or_default(),
    };
    check_len("title", &title, MAX_TITLE)?;
    check_len("body", &caption, MAX_BODY)?;
    if title.trim().is_empty() && caption.trim().is_empty() {
        return Err(invalid("a draft needs a title or a body"));
    }
    let hashtags = take_strings(&body, "hashtags")?.unwrap_or_default();
    check_hashtags(&hashtags)?;
    let platforms = take_platforms(&body)?.unwrap_or_default();
    let aspect = take_string(&body, "aspectRatio")?.unwrap_or_else(|| "4:5".to_string());

    let content = json!({
        "title": title.trim(),
        "caption": caption,
        "hashtags": hashtags,
        "platforms": platforms,
        "aspectRatio": aspect,
    });
    let id = Uuid::new_v4();
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    sqlx::query("INSERT INTO posts(id,tenant_id,current_version,state,created_by) VALUES($1,$2,1,'draft',$3)")
        .bind(id)
        .bind(ctx.tenant_id)
        .bind(ctx.actor_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query("INSERT INTO post_versions(id,tenant_id,post_id,version,content,created_by) VALUES($1,$2,$3,1,$4,$5)")
        .bind(Uuid::new_v4())
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(&content)
        .bind(ctx.actor_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(&mut tx, ctx.tenant_id, ctx.actor_id, "post.draft_created", "post", id, json!({"version": 1}))
        .await
        .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    let row = load_one(&mut *s.pool.acquire().await.map_err(|_| internal())?, ctx.tenant_id, id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    Ok(Json(draft_item(&row, Utc::now(), "Continue editing")))
}

async fn update_draft(
    State(s): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(body): Json<Value>,
) -> WebResult<Json<Value>> {
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let before = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(before) = before else { return Err(not_found()) };
    if before.deleted_at.is_some() {
        return Err(not_found());
    }
    if !matches!(before.state.as_str(), "draft" | "changes_requested") {
        return Err(conflict("only drafts can be edited here"));
    }

    let mut content = before.content.clone();
    if let Some(title) = take_string(&body, "title")? {
        check_len("title", &title, MAX_TITLE)?;
        content["title"] = json!(title);
    }
    let caption = match take_string(&body, "body")? {
        Some(b) => Some(b),
        None => take_string(&body, "caption")?,
    };
    if let Some(caption) = caption {
        check_len("body", &caption, MAX_BODY)?;
        content["caption"] = json!(caption);
    }
    if let Some(tags) = take_strings(&body, "hashtags")? {
        check_hashtags(&tags)?;
        content["hashtags"] = json!(tags);
    }
    if let Some(platforms) = take_platforms(&body)? {
        content["platforms"] = json!(platforms);
    }
    if let Some(feedback) = take_string(&body, "feedback")? {
        check_len("feedback", &feedback, MAX_NOTE)?;
        content["feedback"] = json!(feedback);
    }
    if let Some(aspect) = take_string(&body, "aspectRatio")? {
        check_len("aspectRatio", &aspect, 16)?;
        content["aspectRatio"] = json!(aspect);
    }
    if content_str(&content, "title").trim().is_empty() && content_str(&content, "caption").trim().is_empty() {
        return Err(invalid("a draft needs a title or a body"));
    }

    let version = before.current_version + 1;
    sqlx::query("INSERT INTO post_versions(id,tenant_id,post_id,version,content,created_by) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(Uuid::new_v4())
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(version)
        .bind(&content)
        .bind(ctx.actor_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query("UPDATE posts SET current_version=$3, updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(version)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.draft_saved",
        "post",
        id,
        json!({"version": version, "previous_version": before.current_version}),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    let mut after = before;
    after.content = content;
    after.current_version = version;
    after.updated_at = Utc::now();
    Ok(Json(draft_item(&after, Utc::now(), "Continue editing")))
}

async fn delete_draft(State(s): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> WebResult<Json<Value>> {
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let before = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(before) = before else { return Err(not_found()) };
    if before.deleted_at.is_some() {
        return Err(not_found());
    }
    if !matches!(before.state.as_str(), "draft" | "changes_requested") {
        return Err(conflict("only drafts can be deleted here"));
    }
    let index = drafts_index(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    sqlx::query("UPDATE posts SET deleted_at=now(), updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.draft_deleted",
        "post",
        id,
        json!({"index": index, "previous_state": before.state}),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(json!({"index": index})))
}

async fn restore_draft(State(s): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> WebResult<Json<Value>> {
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let row = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(row) = row else { return Err(not_found()) };
    if row.deleted_at.is_none() {
        return Err(conflict("that draft is not deleted"));
    }
    sqlx::query("UPDATE posts SET deleted_at=NULL, updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.draft_restored",
        "post",
        id,
        json!({"state": row.state}),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    let mut after = row;
    after.deleted_at = None;
    after.updated_at = Utc::now();
    Ok(Json(draft_item(&after, Utc::now(), "Continue editing")))
}

// ---------- posts (create / read) ----------

async fn create_post(State(s): State<AppState>, ctx: TenantContext, Json(body): Json<Value>) -> WebResult<Json<Value>> {
    let title = take_string(&body, "title")?.unwrap_or_default();
    let caption = take_string(&body, "caption")?.unwrap_or_default();
    check_len("title", &title, MAX_TITLE)?;
    check_len("caption", &caption, MAX_BODY)?;
    if title.trim().is_empty() && caption.trim().is_empty() {
        return Err(invalid("a post needs a title or a caption"));
    }
    let hashtags = take_strings(&body, "hashtags")?.unwrap_or_default();
    check_hashtags(&hashtags)?;
    let platforms = take_platforms(&body)?.unwrap_or_default();
    let aspect = take_string(&body, "aspectRatio")?.unwrap_or_else(|| "4:5".to_string());
    let intent = take_string(&body, "intent")?.unwrap_or_else(|| "schedule".to_string());
    let scheduled_at = match take_string(&body, "scheduledAt")? {
        Some(raw) if !raw.trim().is_empty() => Some(
            DateTime::parse_from_rfc3339(&raw)
                .map_err(|_| invalid("scheduledAt must be an RFC 3339 timestamp"))?
                .with_timezone(&Utc),
        ),
        _ => None,
    };

    let (state, scheduled_for, published_at) = match intent.as_str() {
        "publish" => ("published", None, Some(Utc::now())),
        "approval" => ("in_review", scheduled_at, None),
        "schedule" => {
            let when = scheduled_at.ok_or_else(|| invalid("scheduledAt is required to schedule a post"))?;
            if when <= Utc::now() {
                return Err(invalid("scheduledAt must be in the future"));
            }
            ("scheduled", Some(when), None)
        }
        other => return Err(invalid(&format!("unknown intent {other}"))),
    };

    let provider = platforms.first().and_then(|p| provider_of_platform(p));
    let channel_id: Option<Uuid> = match provider {
        Some(provider) => sqlx::query_scalar(
            "SELECT id FROM channels WHERE tenant_id=$1 AND provider=$2 AND is_active ORDER BY created_at LIMIT 1",
        )
        .bind(ctx.tenant_id)
        .bind(provider)
        .fetch_optional(&s.pool)
        .await
        .map_err(|_| internal())?,
        None => None,
    };

    let content = json!({
        "title": title.trim(),
        "caption": caption,
        "hashtags": hashtags,
        "platforms": platforms,
        "aspectRatio": aspect,
    });
    let id = Uuid::new_v4();
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO posts(id,tenant_id,channel_id,current_version,state,scheduled_for,published_at,created_by) \
         VALUES($1,$2,$3,1,$4::post_state,$5,$6,$7)",
    )
    .bind(id)
    .bind(ctx.tenant_id)
    .bind(channel_id)
    .bind(state)
    .bind(scheduled_for)
    .bind(published_at)
    .bind(ctx.actor_id)
    .execute(&mut *tx)
    .await
    .map_err(|_| internal())?;
    sqlx::query("INSERT INTO post_versions(id,tenant_id,post_id,version,content,created_by) VALUES($1,$2,$3,1,$4,$5)")
        .bind(Uuid::new_v4())
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(&content)
        .bind(ctx.actor_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.created",
        "post",
        id,
        json!({"state": state, "intent": intent, "version": 1}),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    let row = load_one(&mut *s.pool.acquire().await.map_err(|_| internal())?, ctx.tenant_id, id)
        .await
        .map_err(|_| internal())?
        .ok_or_else(internal)?;
    Ok(Json(to_item(&row)))
}

async fn get_post(State(s): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> WebResult<Json<Value>> {
    let mut conn = s.pool.acquire().await.map_err(|_| internal())?;
    let row = load_one(&mut conn, ctx.tenant_id, id).await.map_err(|_| internal())?;
    match row {
        Some(row) if row.deleted_at.is_none() => Ok(Json(to_item(&row))),
        _ => Err(not_found()),
    }
}

// ---------- approvals ----------

/// The current version row id for a post, needed because `approvals` is
/// version-pinned.
async fn version_id(tx: &mut Transaction<'_, Postgres>, tenant: Uuid, post: &PostRow) -> Result<Uuid, Response> {
    sqlx::query_scalar("SELECT id FROM post_versions WHERE tenant_id=$1 AND post_id=$2 AND version=$3")
        .bind(tenant)
        .bind(post.id)
        .bind(post.current_version)
        .fetch_one(&mut **tx)
        .await
        .map_err(|_| internal())
}

async fn approve_post(State(s): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> WebResult<Json<Value>> {
    if !can_decide(&s.pool, &ctx).await.map_err(|_| internal())? {
        return Err(forbidden());
    }
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let before = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(before) = before else { return Err(not_found()) };
    if before.deleted_at.is_some() {
        return Err(not_found());
    }
    if !DECIDABLE_STATES.contains(&before.state.as_str()) {
        return Err(conflict("that post is not waiting for approval"));
    }
    let now = Utc::now();
    let when = match before.scheduled_for {
        Some(at) if at > now => at,
        _ => now + Duration::minutes(1),
    };
    let vid = version_id(&mut tx, ctx.tenant_id, &before).await?;
    let index = posts_index(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;

    sqlx::query(
        "INSERT INTO approvals(id,tenant_id,post_id,post_version_id,reviewer_id,decision,comment) \
         VALUES($1,$2,$3,$4,$5,'approved',NULL)",
    )
    .bind(Uuid::new_v4())
    .bind(ctx.tenant_id)
    .bind(id)
    .bind(vid)
    .bind(ctx.actor_id)
    .execute(&mut *tx)
    .await
    .map_err(|_| internal())?;
    sqlx::query("UPDATE posts SET state='scheduled', scheduled_for=$3, updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(when)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.approved",
        "post",
        id,
        json!({
            "decision": "approve",
            "from_state": before.state,
            "from_scheduled_for": before.scheduled_for.map(|d| d.to_rfc3339()),
            "to_state": "scheduled",
            "scheduled_for": when.to_rfc3339(),
            "post_version_id": vid,
        }),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    let before_item = to_item(&before);
    let mut after = before;
    after.state = "scheduled".to_string();
    after.scheduled_for = Some(when);
    after.updated_at = Utc::now();
    Ok(Json(json!({
        "decision": "approve",
        "postId": id.to_string(),
        "index": index,
        "before": before_item,
        "post": to_item(&after),
    })))
}

fn after_clone(p: &PostRow, state: &str, scheduled: Option<DateTime<Utc>>) -> PostRow {
    PostRow {
        id: p.id,
        state: state.to_string(),
        scheduled_for: scheduled,
        published_at: p.published_at,
        created_at: p.created_at,
        updated_at: p.updated_at,
        deleted_at: None,
        current_version: p.current_version,
        provider: p.provider.clone(),
        content: p.content.clone(),
    }
}

fn before_state_schedule(p: &PostRow) -> Option<DateTime<Utc>> {
    p.scheduled_for
}

async fn request_changes(
    State(s): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(body): Json<Value>,
) -> WebResult<Json<Value>> {
    if !can_decide(&s.pool, &ctx).await.map_err(|_| internal())? {
        return Err(forbidden());
    }
    let note = take_string(&body, "note")?.unwrap_or_default();
    if note.trim().is_empty() {
        return Err(invalid("say what needs changing"));
    }
    check_len("note", &note, MAX_NOTE)?;

    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let before = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(before) = before else { return Err(not_found()) };
    if before.deleted_at.is_some() {
        return Err(not_found());
    }
    if !DECIDABLE_STATES.contains(&before.state.as_str()) {
        return Err(conflict("that post is not waiting for approval"));
    }
    let index = posts_index(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let mut content = before.content.clone();
    content["feedback"] = json!(note.trim());
    content["change_request"] = json!(note.trim());
    let version = before.current_version + 1;
    let vid = Uuid::new_v4();
    sqlx::query("INSERT INTO post_versions(id,tenant_id,post_id,version,content,created_by) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(vid)
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(version)
        .bind(&content)
        .bind(ctx.actor_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query("UPDATE posts SET current_version=$3, state='changes_requested', updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(version)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO approvals(id,tenant_id,post_id,post_version_id,reviewer_id,decision,comment) \
         VALUES($1,$2,$3,$4,$5,'changes_requested',$6)",
    )
    .bind(Uuid::new_v4())
    .bind(ctx.tenant_id)
    .bind(id)
    .bind(vid)
    .bind(ctx.actor_id)
    .bind(note.trim())
    .execute(&mut *tx)
    .await
    .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.changes_requested",
        "post",
        id,
        json!({
            "decision": "changes",
            "from_state": before.state,
            "from_scheduled_for": before.scheduled_for.map(|d| d.to_rfc3339()),
            "to_state": "changes_requested",
            "version": version,
            "note": note.trim(),
        }),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    Ok(Json(json!({
        "decision": "changes",
        "postId": id.to_string(),
        "index": index,
        "before": to_item(&before),
        "draftId": id.to_string(),
    })))
}

async fn reject_post(State(s): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> WebResult<Json<Value>> {
    if !can_decide(&s.pool, &ctx).await.map_err(|_| internal())? {
        return Err(forbidden());
    }
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let before = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(before) = before else { return Err(not_found()) };
    if before.deleted_at.is_some() {
        return Err(not_found());
    }
    if !DECIDABLE_STATES.contains(&before.state.as_str()) {
        return Err(conflict("that post is not waiting for approval"));
    }
    let index = posts_index(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    sqlx::query("UPDATE posts SET state='draft', scheduled_for=NULL, updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.rejected",
        "post",
        id,
        json!({
            "decision": "reject",
            "from_state": before.state,
            "from_scheduled_for": before.scheduled_for.map(|d| d.to_rfc3339()),
            "to_state": "draft",
        }),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    Ok(Json(json!({
        "decision": "reject",
        "postId": id.to_string(),
        "index": index,
        "before": to_item(&before),
        "draftId": id.to_string(),
    })))
}

async fn undo_decision(State(s): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> WebResult<Json<Value>> {
    if !can_decide(&s.pool, &ctx).await.map_err(|_| internal())? {
        return Err(forbidden());
    }
    let mut tx = s.pool.begin().await.map_err(|_| internal())?;
    let current = load_one(&mut tx, ctx.tenant_id, id).await.map_err(|_| internal())?;
    let Some(current) = current else { return Err(not_found()) };
    if current.deleted_at.is_some() {
        return Err(not_found());
    }
    // The last decision recorded for this post is the one Undo reverses.
    let row = sqlx::query(
        "SELECT action, details FROM audit_log \
         WHERE tenant_id=$1 AND resource_type='post' AND resource_id=$2 \
           AND action IN ('post.approved','post.changes_requested','post.rejected') \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.tenant_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| internal())?;
    let Some(row) = row else { return Err(conflict("nothing to undo")) };
    let details: Value = row.try_get("details").unwrap_or_else(|_| json!({}));
    let to_state = details.get("to_state").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let from_state = details.get("from_state").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    if to_state.is_empty() || from_state.is_empty() {
        return Err(conflict("the previous decision cannot be reversed"));
    }
    if current.state != to_state {
        return Err(conflict("the post has changed since that decision"));
    }
    let restore_scheduled = details.get("from_scheduled_for").and_then(|v| v.as_str()).map(str::to_string);

    sqlx::query("UPDATE posts SET state=$3::post_state, scheduled_for=$4::timestamptz, updated_at=now() WHERE tenant_id=$1 AND id=$2")
        .bind(ctx.tenant_id)
        .bind(id)
        .bind(&from_state)
        .bind(&restore_scheduled)
        .execute(&mut *tx)
        .await
        .map_err(|_| internal())?;
    audit(
        &mut tx,
        ctx.tenant_id,
        ctx.actor_id,
        "post.decision_undone",
        "post",
        id,
        json!({"undone_action": row.try_get::<String, _>("action").unwrap_or_default(), "from_state": current.state, "to_state": from_state}),
    )
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    let mut after = current;
    after.state = from_state;
    after.scheduled_for = restore_scheduled.and_then(|s| DateTime::parse_from_rfc3339(&s).ok().map(|d| d.with_timezone(&Utc)));
    after.updated_at = Utc::now();
    Ok(Json(to_item(&after)))
}

// ---------- accounts ----------

fn account_view(platform: &str, handle: Option<String>, status: &str, note: Option<String>) -> Value {
    let (badge, badge_bg, _) = platform_meta(platform);
    json!({
        "platform": platform,
        "badge": badge,
        "badgeBg": badge_bg,
        "handle": handle.unwrap_or_default(),
        "note": note.unwrap_or_default(),
        "status": status,
        "id": format!("acc-{platform}"),
    })
}

async fn cancel_connect(State(s): State<AppState>, ctx: TenantContext, Path(platform): Path<String>) -> WebResult<Json<Value>> {
    let provider = provider_of_platform(&platform).ok_or_else(|| invalid("unknown platform"))?;
    let updated = sqlx::query(
        "UPDATE channels SET is_active=false, updated_at=now() WHERE tenant_id=$1 AND provider=$2 RETURNING display_name, metadata",
    )
    .bind(ctx.tenant_id)
    .bind(provider)
    .fetch_optional(&s.pool)
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO audit_log(tenant_id,actor_id,action,resource_type,details) \
         VALUES($1,$2,'channel.connect_cancelled','channel',$3)",
    )
    .bind(ctx.tenant_id)
    .bind(ctx.actor_id)
    .bind(json!({"platform": platform}))
    .execute(&s.pool)
    .await
    .map_err(|_| internal())?;
    match updated {
        Some(r) => {
            let handle: Option<String> = r.try_get("display_name").ok().flatten();
            let metadata: Value = r.try_get("metadata").unwrap_or_else(|_| json!({}));
            Ok(Json(account_view(
                &platform,
                handle,
                "disconnected",
                metadata.get("note").and_then(|n| n.as_str()).map(str::to_string),
            )))
        }
        None => Ok(Json(account_view(&platform, None, "disconnected", None))),
    }
}

async fn disconnect_account(State(s): State<AppState>, ctx: TenantContext, Path(platform): Path<String>) -> WebResult<Json<Value>> {
    let provider = provider_of_platform(&platform).ok_or_else(|| invalid("unknown platform"))?;
    let updated = sqlx::query(
        "UPDATE channels SET is_active=false, display_name=NULL, external_account_id=NULL, \
                credentials_ciphertext=NULL, updated_at=now() \
         WHERE tenant_id=$1 AND provider=$2 RETURNING id",
    )
    .bind(ctx.tenant_id)
    .bind(provider)
    .fetch_optional(&s.pool)
    .await
    .map_err(|_| internal())?;
    let Some(r) = updated else { return Err(not_found()) };
    let channel_id: Uuid = r.try_get("id").map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO audit_log(tenant_id,actor_id,action,resource_type,resource_id,details) \
         VALUES($1,$2,'channel.disconnected','channel',$3,$4)",
    )
    .bind(ctx.tenant_id)
    .bind(ctx.actor_id)
    .bind(channel_id)
    .bind(json!({"platform": platform}))
    .execute(&s.pool)
    .await
    .map_err(|_| internal())?;
    Ok(Json(account_view(&platform, None, "disconnected", None)))
}

// ---------- analytics history ----------

pub struct SeriesDay {
    pub date: String,
    pub label: String,
    pub published: i64,
    pub scheduled: i64,
    pub engagement: i64,
}

/// Real daily counts for the last `days` days, built from posts, post dates and
/// metric snapshots. Days with nothing are zero, which is a fact, not a gap.
pub async fn daily_series(pool: &sqlx::PgPool, tenant: Uuid, days: i64) -> Result<Vec<SeriesDay>, sqlx::Error> {
    let rows = sqlx::query(
        "WITH d AS (SELECT generate_series(current_date - ($2::int - 1) * interval '1 day', current_date, interval '1 day')::date AS day) \
         SELECT d.day::text AS date, to_char(d.day, 'DD Mon') AS label, \
           (SELECT count(*) FROM posts p WHERE p.tenant_id=$1 AND p.deleted_at IS NULL AND p.state='published' AND p.published_at::date=d.day) AS published, \
           (SELECT count(*) FROM posts p WHERE p.tenant_id=$1 AND p.deleted_at IS NULL AND p.state='scheduled' AND p.scheduled_for::date=d.day) AS scheduled, \
           (SELECT COALESCE(sum(COALESCE((m.metrics->>'likes')::bigint,0)+COALESCE((m.metrics->>'comments')::bigint,0) \
                          +COALESCE((m.metrics->>'shares')::bigint,0)+COALESCE((m.metrics->>'clicks')::bigint,0)),0)::bigint \
              FROM metric_snapshots m WHERE m.tenant_id=$1 AND m.captured_at::date=d.day) AS engagement \
         FROM d ORDER BY d.day",
    )
    .bind(tenant)
    .bind(days as i32)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(SeriesDay {
                date: r.try_get("date")?,
                label: r.try_get("label")?,
                published: r.try_get("published").unwrap_or(0),
                scheduled: r.try_get("scheduled").unwrap_or(0),
                engagement: r.try_get("engagement").unwrap_or(0),
            })
        })
        .collect()
}

/// SVG polyline points for a 72x24 sparkline, scaled to the real series.
pub fn spark_points(values: &[i64]) -> String {
    if values.is_empty() {
        return String::new();
    }
    let max = *values.iter().max().unwrap_or(&0);
    let min = *values.iter().min().unwrap_or(&0);
    let span = (max - min).max(1) as f64;
    let step = if values.len() > 1 { 68.0 / (values.len() - 1) as f64 } else { 68.0 };
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = 2.0 + i as f64 * step;
            let y = if max == min { 12.0 } else { 21.0 - ((*v - min) as f64 / span) * 17.0 };
            format!("{x:.0},{y:.0}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

async fn history(State(s): State<AppState>, ctx: TenantContext) -> WebResult<Json<Value>> {
    let days = daily_series(&s.pool, ctx.tenant_id, 14).await.map_err(|_| internal())?;
    let published: i64 = days.iter().map(|d| d.published).sum();
    let scheduled: i64 = days.iter().map(|d| d.scheduled).sum();
    let engagement: i64 = days.iter().map(|d| d.engagement).sum();
    Ok(Json(json!({
        "windowDays": days.len(),
        "days": days.iter().map(|d| json!({
            "date": d.date,
            "label": d.label,
            "published": d.published,
            "scheduled": d.scheduled,
            "engagement": d.engagement,
        })).collect::<Vec<_>>(),
        "totals": {"published": published, "scheduled": scheduled, "engagement": engagement},
    })))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/posts", post(create_post))
        .route("/posts/:id", get_post_route())
        .route("/posts/:id/approve", post(approve_post))
        .route("/posts/:id/request-changes", post(request_changes))
        .route("/posts/:id/reject", post(reject_post))
        .route("/posts/:id/undo-decision", post(undo_decision))
        .route("/drafts", post(create_draft))
        .route("/drafts/:id", patch(update_draft).delete(delete_draft))
        .route("/drafts/:id/restore", post(restore_draft))
        .route("/accounts/:platform", delete(disconnect_account))
        .route("/accounts/:platform/cancel", post(cancel_connect))
        .route("/analytics/history", axum::routing::get(history))
}

fn get_post_route() -> axum::routing::MethodRouter<AppState> {
    axum::routing::get(get_post)
}

/// Pure input and series helpers. No database, so these run in `cargo test`
/// without a Postgres instance.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tags(platforms: &[&str]) -> serde_json::Value {
        json!({ "platforms": platforms })
    }

    #[test]
    fn platforms_are_short_codes_only() {
        let ok = take_platforms(&tags(&["ig", "li"])).expect("known codes accepted");
        assert_eq!(ok, Some(vec!["ig".to_string(), "li".to_string()]));
        assert!(take_platforms(&tags(&["instagram"])).is_err());
        assert!(take_platforms(&tags(&["ig", "ig"])).unwrap().unwrap().len() == 1);
        assert_eq!(take_platforms(&json!({})).unwrap(), None);
    }

    #[test]
    fn length_limits_are_enforced() {
        assert!(check_len("title", "short", MAX_TITLE).is_ok());
        let long = "x".repeat(MAX_TITLE + 1);
        assert!(check_len("title", &long, MAX_TITLE).is_err());
        let long_body = "y".repeat(MAX_BODY + 1);
        assert!(check_len("body", &long_body, MAX_BODY).is_err());
    }

    #[test]
    fn hashtags_cap_at_thirty() {
        let many: Vec<String> = (0..MAX_HASHTAGS + 1).map(|i| format!("t{i}")).collect();
        assert!(check_hashtags(&many).is_err());
        let few: Vec<String> = (0..3).map(|i| format!("t{i}")).collect();
        assert!(check_hashtags(&few).is_ok());
    }

    #[test]
    fn platform_maps_to_a_provider() {
        assert_eq!(provider_of_platform("ig"), Some("instagram"));
        assert_eq!(provider_of_platform("nope"), None);
    }

    #[test]
    fn sparkline_handles_empty_and_flat_series() {
        assert_eq!(spark_points(&[]), "");
        let flat = spark_points(&[0, 0, 0]);
        assert_eq!(flat.matches(',').count(), 3);
        let rising = spark_points(&[0, 1, 4]);
        let ys: Vec<f64> = rising
            .split(' ')
            .map(|p| p.split(',').nth(1).unwrap().parse().unwrap())
            .collect();
        assert!(ys[0] > ys[2], "a rising series must rise on screen");
    }
}
