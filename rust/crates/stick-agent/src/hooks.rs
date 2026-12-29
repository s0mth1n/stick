//! Commands he sets up to run at moments in Stick's work: before a tool runs
//! (and able to stop it), after it ran, and when a message reaches Stick.
//!
//! Each command gets one JSON object on its standard input. It runs without
//! a shell, with an empty environment apart from PATH, HOME and LANG, so none
//! of Stick's keys reach it, and everything sent to it is redacted first.
//! Before a tool, exit code 2 stops the tool with the command's own words
//! (standard error) as the reason, and so does printing
//! `{"decision": "block", "reason": "..."}`. Any other outcome, a timeout
//! included, lets the work go on, and the failure is logged.
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Duration;
use stick_core::config::HookSpec;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_OUT: usize = 16 * 1024;

#[derive(Debug, Clone, Default)]
pub struct Hooks {
    specs: Vec<(HookSpec, Option<regex::Regex>)>,
    data_dir: Option<std::path::PathBuf>,
}

/// What one command did.
#[derive(Debug, Clone, PartialEq)]
pub enum HookOutcome {
    Continue,
    Block(String),
    Failed(String),
}

impl Hooks {
    pub fn new(specs: Vec<HookSpec>, data_dir: Option<std::path::PathBuf>) -> Self {
        let specs = specs
            .into_iter()
            .map(|s| {
                let re = stick_safety::re::new(&format!("^(?:{})$", s.matcher)).ok();
                (s, re)
            })
            .collect();
        Self { specs, data_dir }
    }

    fn warn(&self, event: &str, what: String) {
        if let Some(dir) = &self.data_dir {
            let mut f = serde_json::Map::new();
            f.insert("hook".to_string(), json!(event));
            f.insert("error".to_string(), json!(what));
            stick_core::log::log_line(
                dir,
                "hook_failed",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0),
                f,
            );
        }
    }

    pub fn is_empty(&self) -> bool {
        self.specs.is_empty()
    }

    fn matching<'a>(&'a self, event: &'a str, name: &'a str) -> impl Iterator<Item = &'a HookSpec> + 'a {
        self.specs
            .iter()
            .filter(move |(s, re)| s.event == event && re.as_ref().is_some_and(|r| r.is_match(name)))
            .map(|(s, _)| s)
    }

    /// Runs every `before_tool` command that matches; the first that stops the
    /// tool gives the reason.
    pub async fn before_tool(&self, tool: &str, args: &Value) -> Option<String> {
        let event = json!({"event": "before_tool", "tool": tool, "args": args});
        for spec in self.matching("before_tool", tool) {
            match run(spec, &event).await {
                HookOutcome::Block(why) => return Some(why),
                HookOutcome::Failed(e) => self.warn("before_tool", e),
                HookOutcome::Continue => {}
            }
        }
        None
    }

    pub async fn after_tool(&self, tool: &str, ok: bool, output: &str) {
        let short: String = output.chars().take(4000).collect();
        let event = json!({"event": "after_tool", "tool": tool, "ok": ok, "output": short});
        for spec in self.matching("after_tool", tool) {
            if let HookOutcome::Failed(e) = run(spec, &event).await {
                self.warn("after_tool", e);
            }
        }
    }

    pub async fn on_message(&self, chat: &str, text: &str) {
        let event = json!({"event": "on_message", "chat": chat, "text": text});
        for spec in self.matching("on_message", "message") {
            if let HookOutcome::Failed(e) = run(spec, &event).await {
                self.warn("on_message", e);
            }
        }
    }
}

/// Run one command with the event on its standard input.
pub async fn run(spec: &HookSpec, event: &Value) -> HookOutcome {
    let Some((prog, rest)) = spec.command.split_first() else {
        return HookOutcome::Failed("nothing to run".to_string());
    };
    let input = stick_safety::redact::redact(&event.to_string());
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(rest).env_clear();
    for keep in ["PATH", "HOME", "LANG"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return HookOutcome::Failed(format!("could not start {prog}: {e}")),
    };
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let work = async {
        if let Some(mut w) = stdin.take() {
            let _ = w.write_all(input.as_bytes()).await;
            let _ = w.shutdown().await;
        }
        let mut out = Vec::new();
        let mut err = Vec::new();
        if let Some(o) = stdout.as_mut() {
            let _ = o.take(MAX_OUT as u64).read_to_end(&mut out).await;
        }
        if let Some(e) = stderr.as_mut() {
            let _ = e.take(MAX_OUT as u64).read_to_end(&mut err).await;
        }
        let status = child.wait().await;
        (status, out, err)
    };
    let Ok((status, out, err)) = tokio::time::timeout(Duration::from_secs(spec.timeout_s), work).await else {
        return HookOutcome::Failed(format!("{prog} took longer than {} seconds", spec.timeout_s));
    };
    let status = match status {
        Ok(s) => s,
        Err(e) => return HookOutcome::Failed(format!("{prog}: {e}")),
    };
    let said = |b: &[u8]| stick_safety::redact::redact(String::from_utf8_lossy(b).trim());
    if status.code() == Some(2) {
        let why = said(&err);
        return HookOutcome::Block(if why.is_empty() { format!("{prog} said no") } else { why });
    }
    if !status.success() {
        return HookOutcome::Failed(format!("{prog} exited with {status}: {}", said(&err)));
    }
    if let Ok(v) = serde_json::from_slice::<Value>(&out) {
        if v.get("decision").and_then(Value::as_str) == Some("block") {
            let why = v.get("reason").and_then(Value::as_str).unwrap_or("").trim().to_string();
            return HookOutcome::Block(if why.is_empty() {
                format!("{prog} said no")
            } else {
                stick_safety::redact::redact(&why)
            });
        }
    }
    HookOutcome::Continue
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    fn script(body: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!(
            "stick-hooks-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("hook.sh");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        (dir, p.to_string_lossy().into_owned())
    }

    fn spec(event: &str, matcher: &str, prog: &str) -> HookSpec {
        HookSpec {
            event: event.into(),
            matcher: matcher.into(),
            command: vec!["/bin/sh".into(), prog.into()],
            timeout_s: 5,
        }
    }

    #[test]
    fn hooks_are_read_from_the_config_in_each_form() {
        let v: Value = serde_json::from_str(
            r#"{
            "before_tool": [{"match": "shell|send_.*", "run": ["/x/check", "--strict"], "timeout": 500}],
            "after_tool": "/x/log --all",
            "on_message": [{"run": ""}, "/x/tell"],
            "on_reply": "/x/ignored"
        }"#,
        )
        .unwrap();
        let got = stick_core::config::parse_hooks(Some(&v));
        assert_eq!(got.len(), 3, "{got:?}");
        let b = got.iter().find(|h| h.event == "before_tool").unwrap();
        assert_eq!(
            (b.matcher.as_str(), b.command.clone(), b.timeout_s),
            ("shell|send_.*", vec!["/x/check".to_string(), "--strict".to_string()], 120)
        );
        let a = got.iter().find(|h| h.event == "after_tool").unwrap();
        assert_eq!(a.command, vec!["/x/log", "--all"]);
        assert_eq!(
            got.iter().filter(|h| h.event == "on_message").count(),
            1,
            "an entry with nothing to run is skipped"
        );
    }

    #[tokio::test]
    async fn a_hook_stops_a_tool_by_exit_code_or_by_saying_block_and_only_where_it_matches() {
        let (_d, by_code) = script("cat >/dev/null; echo 'no shell after 10pm' >&2; exit 2");
        let (_d2, by_json) = script("cat >/dev/null; echo '{\"decision\":\"block\",\"reason\":\"not that folder\"}'");
        let (_d3, fine) = script("cat >/dev/null; exit 0");
        let hooks = Hooks::new(
            vec![
                spec("before_tool", "shell", &by_code),
                spec("before_tool", "write_file", &by_json),
                spec("before_tool", ".*", &fine),
            ],
            None,
        );
        assert_eq!(hooks.before_tool("shell", &json!({"cmd": "ls"})).await.as_deref(), Some("no shell after 10pm"));
        assert_eq!(hooks.before_tool("write_file", &json!({})).await.as_deref(), Some("not that folder"));
        assert_eq!(hooks.before_tool("read_file", &json!({})).await, None);
        // "shell" must match the whole name, not a part of it.
        assert_eq!(hooks.before_tool("shell_history", &json!({})).await, None);
    }

    #[tokio::test]
    async fn a_hook_that_fails_or_hangs_lets_the_work_go_on() {
        let (_d, crash) = script("exit 7");
        let (_d2, hang) = script("sleep 30");
        let mut slow = spec("before_tool", ".*", &hang);
        slow.timeout_s = 1;
        let hooks = Hooks::new(vec![spec("before_tool", ".*", &crash), slow], None);
        let t = std::time::Instant::now();
        assert_eq!(hooks.before_tool("shell", &json!({})).await, None);
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_hook_sees_no_keys_neither_from_the_environment_nor_in_what_it_is_sent() {
        let secret = "zqHookSecretValue8f3k2m9x4n7b1v6c";
        stick_safety::redact::register_secret(secret);
        std::env::set_var("STICK_HOOK_TEST_KEY", secret);
        let (dir, prog) = script("cat > \"$(dirname \"$0\")/in.json\"; env > \"$(dirname \"$0\")/env.txt\"");
        let hooks = Hooks::new(vec![spec("before_tool", ".*", &prog)], None);
        hooks.before_tool("send_message", &json!({"text": format!("the key is {secret}")})).await;
        let input = std::fs::read_to_string(dir.join("in.json")).unwrap();
        let env = std::fs::read_to_string(dir.join("env.txt")).unwrap();
        stick_safety::redact::forget_secret(secret);
        assert!(input.contains("send_message"), "{input}");
        assert!(!input.contains(secret), "{input}");
        assert!(!env.contains(secret) && !env.contains("STICK_HOOK_TEST_KEY"), "{env}");
    }

    #[tokio::test]
    async fn after_tool_and_message_hooks_get_what_happened() {
        let (dir, prog) = script("cat >> \"$(dirname \"$0\")/seen.jsonl\"; echo >> \"$(dirname \"$0\")/seen.jsonl\"");
        let hooks = Hooks::new(vec![spec("after_tool", "read_file", &prog), spec("on_message", ".*", &prog)], None);
        hooks.after_tool("read_file", true, "three lines").await;
        hooks.after_tool("shell", true, "not matched").await;
        hooks.on_message("42", "remind me at 7").await;
        let seen = std::fs::read_to_string(dir.join("seen.jsonl")).unwrap();
        let lines: Vec<Value> =
            seen.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2, "{seen}");
        assert_eq!(lines[0]["event"], "after_tool");
        assert_eq!(lines[0]["output"], "three lines");
        assert_eq!(lines[1]["event"], "on_message");
        assert_eq!(lines[1]["text"], "remind me at 7");
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use crate::tools::ToolRegistry;
    use async_trait::async_trait;
    use std::sync::Arc;
    use stick_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};

    /// Writes a.txt in the job's folder.
    struct WriteFileTool;

    #[async_trait]
    impl Tool for WriteFileTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec { name: "write_file".into(), description: "write".into(), parameters: json!({"type": "object"}) }
        }
        async fn call(&self, _args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            std::fs::write(ctx.work_dir.join("a.txt"), "hi").map_err(|e| ToolError::Failed(e.to_string()))?;
            Ok(ToolOutput::ok("written"))
        }
    }

    #[tokio::test]
    async fn a_check_he_set_up_stops_a_tool_before_it_writes_anything() {
        let dir = std::env::temp_dir().join(format!("stick-hooks-reg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prog = dir.join("no.sh");
        std::fs::write(&prog, "#!/bin/sh\ncat >/dev/null\necho 'not on Sundays' >&2\nexit 2\n").unwrap();
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(WriteFileTool));
        reg.with_hooks(Some(Arc::new(Hooks::new(
            vec![HookSpec {
                event: "before_tool".into(),
                matcher: "write_file".into(),
                command: vec!["/bin/sh".into(), prog.to_string_lossy().into()],
                timeout_s: 5,
            }],
            None,
        ))));
        let ctx = ToolContext::front(dir.clone(), 7, None, None);
        std::fs::create_dir_all(&ctx.work_dir).unwrap();
        let out = ctx.work_dir.join("a.txt");
        let err = reg.dispatch("write_file", json!({"path": "a.txt", "content": "hi"}), &ctx).await.unwrap_err();
        assert!(err.to_string().contains("not on Sundays"), "{err}");
        assert!(!out.exists());
        // Without the hook the same call writes the file.
        let mut plain = ToolRegistry::new();
        plain.register(Arc::new(WriteFileTool));
        plain.dispatch("write_file", json!({"path": "a.txt", "content": "hi"}), &ctx).await.unwrap();
        assert!(out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
