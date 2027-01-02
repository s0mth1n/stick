//! His to-do list and projects, kept by plain words. Reading it back is
//! `his_things`; this is the writing half.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use stick_core::{AccessMode, Clock, Store, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

pub(crate) struct TodoTool {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
}

impl TodoTool {
    pub(crate) fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    fn open_list(&self) -> Result<String, ToolError> {
        let rows = self.store.todos_open().map_err(failed)?;
        if rows.is_empty() {
            return Ok("No open todos.".to_string());
        }
        let projects = self.store.projects_summary().map_err(failed)?;
        Ok(rows
            .iter()
            .map(|r| {
                let project = r
                    .project_id
                    .and_then(|id| projects.iter().find(|p| p.id == id))
                    .map(|p| format!(" [{}]", p.name))
                    .unwrap_or_default();
                let urgent = if r.priority == "high" { " (high)" } else { "" };
                format!("{}. {}{urgent}{project}", r.id, r.text)
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

/// A project named like one of his lists ("shopping lists", "read later")
/// is kept under the list's own name, so the lists tool finds it.
fn project_name(name: &str) -> String {
    if crate::tools_lists::is_list_name(name) {
        crate::tools_lists::list_name(name)
    } else {
        name.to_string()
    }
}

fn failed(e: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(e.to_string())
}

#[async_trait]
impl Tool for TodoTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo".to_string(),
            description: "His to-do list. add (text; optional priority and project), done or remove (id), list, or new_project (project). Something to be reminded of at a time is set_reminder, not a todo.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["add", "done", "remove", "list", "new_project"]},
                    "text": {"type": "string"},
                    "id": {"type": "integer"},
                    "priority": {"type": "string", "enum": ["high", "med", "low"]},
                    "project": {"type": "string"}
                },
                "required": ["action"]
            }),
        }
    }

    fn access_mode(&self) -> AccessMode {
        AccessMode::Write
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let field = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("").trim();
        let id = args.get("id").and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()));
        let now = self.clock.now_unix();
        let text = match field("action") {
            "add" => {
                let what = field("text");
                if what.is_empty() {
                    return Err(ToolError::InvalidArgs("what should the todo say?".to_string()));
                }
                let project = match field("project") {
                    "" => None,
                    name => Some(self.store.project_add(&project_name(name), now).map_err(failed)?),
                };
                let priority = match field("priority") {
                    "high" => "high",
                    "low" => "low",
                    _ => "med",
                };
                let what = stick_safety::redact::scrub_ingest(what).0;
                let new = self.store.todo_add(&what, priority, project, now).map_err(failed)?;
                format!("Todo {new} added.")
            }
            act @ ("done" | "remove") => {
                let Some(id) = id else {
                    return Err(ToolError::InvalidArgs(format!(
                        "give the id of the todo. Open ones:\n{}",
                        self.open_list()?
                    )));
                };
                let changed = if act == "done" { self.store.todo_done(id, now) } else { self.store.todo_remove(id) }
                    .map_err(failed)?;
                if !changed {
                    return Ok(ToolOutput::ok(format!(
                        "There is no open todo {id}. Open ones:\n{}",
                        self.open_list()?
                    )));
                }
                if act == "done" {
                    format!("Todo {id} done.")
                } else {
                    format!("Todo {id} removed.")
                }
            }
            "list" => self.open_list()?,
            "new_project" => {
                let name = field("project");
                if name.is_empty() {
                    return Err(ToolError::InvalidArgs("name the project".to_string()));
                }
                let name = project_name(name);
                self.store.project_add(&name, now).map_err(failed)?;
                format!("Project {name} is there.")
            }
            other => {
                return Err(ToolError::InvalidArgs(format!("unknown action {other:?}")));
            }
        };
        Ok(ToolOutput::ok(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "add bread to my shopping lists" through todo lands on the same list
    /// the lists tool keeps; an ordinary project keeps its own name.
    #[tokio::test]
    async fn a_project_named_like_a_list_is_kept_under_the_lists_name() {
        let dir = std::env::temp_dir().join(format!("stick-todo-lists-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let t = TodoTool::new(Arc::clone(&store), Arc::new(stick_core::clock::FakeClock::new(1_799_000_000.0)));
        let ctx = ToolContext::front(std::env::temp_dir(), 1, None, None);
        t.call(json!({"action": "add", "text": "bread", "project": "my Shopping Lists"}), &ctx).await.unwrap();
        t.call(json!({"action": "add", "text": "fix CI", "project": "Stick"}), &ctx).await.unwrap();
        let names: Vec<String> = store.projects_summary().unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["Shopping list".to_string(), "Stick".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
