//! Google Tasks (tasks/v1): his task lists and the tasks in them. Listing
//! only reads; adding, completing and deleting change one task each.

use crate::google::auth::GoogleAuth;
use serde_json::{json, Value};
use std::time::Duration;

pub const DEFAULT_BASE_URL: &str = "https://tasks.googleapis.com/tasks/v1";

/// One task list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskList {
    pub id: String,
    pub title: String,
}

/// One task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub notes: String,
    /// `YYYY-MM-DD` when it has a due date.
    pub due: String,
    pub done: bool,
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn task_of(v: &Value) -> Task {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    Task {
        id: s("id"),
        title: s("title"),
        notes: s("notes"),
        due: s("due").chars().take(10).collect(),
        done: s("status") == "completed",
    }
}

/// His task lists, as Google answered (status, lists).
pub async fn lists(auth: &GoogleAuth, base_url: &str) -> Result<(u16, Value, Vec<TaskList>), String> {
    let base = base_url.trim_end_matches('/');
    let (status, body) =
        auth.call("GET", &format!("{base}/users/@me/lists?maxResults=100"), None, Duration::from_secs(12)).await?;
    let out = body
        .get("items")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|l| TaskList {
                    id: l.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                    title: l.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                })
                .filter(|l| !l.id.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok((status, body, out))
}

/// The tasks in one list; finished ones only when `with_done`.
pub async fn tasks(
    auth: &GoogleAuth,
    base_url: &str,
    list: &str,
    with_done: bool,
) -> Result<(u16, Value, Vec<Task>), String> {
    let base = base_url.trim_end_matches('/');
    let url =
        format!("{base}/lists/{}/tasks?maxResults=100&showCompleted={with_done}&showHidden={with_done}", enc(list));
    let (status, body) = auth.call("GET", &url, None, Duration::from_secs(12)).await?;
    let out = body.get("items").and_then(Value::as_array).map(|a| a.iter().map(task_of).collect()).unwrap_or_default();
    Ok((status, body, out))
}

/// The body of a new task. `due` is `YYYY-MM-DD` (Google keeps only the date).
pub fn new_task_body(title: &str, notes: &str, due: &str) -> Value {
    let mut b = json!({ "title": title });
    if !notes.is_empty() {
        b["notes"] = json!(notes);
    }
    if !due.is_empty() {
        b["due"] = json!(format!("{due}T00:00:00.000Z"));
    }
    b
}

pub async fn add(auth: &GoogleAuth, base_url: &str, list: &str, body: &Value) -> Result<(u16, Task), String> {
    let base = base_url.trim_end_matches('/');
    let (status, v) =
        auth.call("POST", &format!("{base}/lists/{}/tasks", enc(list)), Some(body), Duration::from_secs(12)).await?;
    Ok((status, task_of(&v)))
}

pub async fn complete(auth: &GoogleAuth, base_url: &str, list: &str, id: &str) -> Result<(u16, Task), String> {
    let base = base_url.trim_end_matches('/');
    let (status, v) = auth
        .call(
            "PATCH",
            &format!("{base}/lists/{}/tasks/{}", enc(list), enc(id)),
            Some(&json!({ "status": "completed" })),
            Duration::from_secs(12),
        )
        .await?;
    Ok((status, task_of(&v)))
}

pub async fn delete(auth: &GoogleAuth, base_url: &str, list: &str, id: &str) -> Result<(u16, Value), String> {
    let base = base_url.trim_end_matches('/');
    auth.call("DELETE", &format!("{base}/lists/{}/tasks/{}", enc(list), enc(id)), None, Duration::from_secs(12)).await
}
