//! `start_task_session` / `stop_task_session`: the main AI launches and
//! stops worker sessions on plan tasks, each in a detached tmux session
//! named `agent-{profile}-{sessionId[..8]}` on the app's tmux server.
//!
//! The handlers talk to a [`Backend`] so tests need neither tmux nor the
//! API; [`Live`] is the production wiring.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::agent_task::{AgentProfileView, Mode, StartOptions, Started};
use crate::fubbik::{PlanDetail, Task};

const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DEFAULT_MAX_PARALLEL: usize = 3;
const BUILTIN_PROFILE: &str = "claude";

/// What a session needs to be cleaned up later, kept on its tmux session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub plan_id: String,
    pub task_id: String,
    pub run_id: Option<String>,
}

pub trait Backend {
    fn allowed(&self) -> bool;
    /// The server's enabled feature groups.
    fn capabilities(&self) -> Result<Vec<String>, String>;
    fn profiles(&self) -> Result<Vec<AgentProfileView>, String>;
    fn plan_detail(&self, plan_id: &str) -> Result<PlanDetail, String>;
    /// Free memory, when it has been measured.
    fn free_bytes(&self) -> Option<u64>;
    fn tmux_sessions(&self) -> Vec<String>;
    fn start(
        &self,
        repo: &Path,
        plan: &PlanDetail,
        task: &Task,
        opts: &StartOptions,
    ) -> Result<Started, String>;
    fn launch(&self, name: &str, cwd: &Path, command: &str, meta: &Meta) -> Result<(), String>;
    fn meta(&self, name: &str) -> Option<Meta>;
    fn kill(&self, name: &str) -> Result<(), String>;
    fn release_task(&self, plan_id: &str, task_id: &str, run_id: &str) -> Result<(), String>;
    fn ack_run(&self, plan_id: &str, run_id: &str, status: &str) -> Result<(), String>;
    /// Move an in-progress task back to `pending`.
    fn reset_task(&self, plan_id: &str, task_id: &str) -> Result<(), String>;
    fn attach_command(&self, name: &str) -> String;
}

pub fn start(backend: &dyn Backend, repos: &[Value], args: &Value) -> Result<Value, String> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str);
    if !backend.allowed() {
        return Err(
            "starting agent sessions is off: turn on Settings → Allow agents to start sessions"
                .into(),
        );
    }
    if !backend.capabilities()?.iter().any(|f| f == "coordination") {
        return Err("the coordination feature is off on this fubbik server".into());
    }
    let repo = super::find_repo(repos, arg("repo").ok_or("repo is required")?)?;
    let repo_path = PathBuf::from(repo["path"].as_str().unwrap_or_default());
    let plan_id = arg("planId").ok_or("planId is required")?;
    let task_id = arg("taskId").ok_or("taskId is required")?;
    let parent_run_id = arg("parentRunId").ok_or("parentRunId is required")?;
    let new_worktree = args
        .get("newWorktree")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let plan = backend.plan_detail(plan_id)?;
    let task = plan
        .tasks
        .iter()
        .find(|t| t.id == task_id)
        .ok_or_else(|| format!("no task {task_id} in plan {plan_id}"))?;
    // The argument, else the task's own profile, else the built-in claude.
    let profile_name = arg("profile")
        .or(task.agent_profile.as_deref())
        .unwrap_or(BUILTIN_PROFILE)
        .to_string();
    let profile_name = profile_name.as_str();
    if profile_name == "human" {
        return Err("profile \"human\" is the user; humans are not dispatched".into());
    }
    let profiles = backend.profiles()?;
    let found = profiles.into_iter().find(|p| p.name == profile_name);
    let explicit = arg("profile").is_some() || task.agent_profile.is_some();
    // Always pass a profile so the run joins with its name as a capability.
    let (profile, max_parallel) = match found {
        Some(p) => {
            let max = p.max_parallel;
            (p, max)
        }
        None if profile_name == BUILTIN_PROFILE => (
            AgentProfileView {
                name: BUILTIN_PROFILE.into(),
                command: "claude --session-id {session_id} \"$(cat '{prompt_file}')\"".into(),
                max_parallel: DEFAULT_MAX_PARALLEL,
            },
            DEFAULT_MAX_PARALLEL,
        ),
        None if explicit => return Err(format!("unknown agent profile: {profile_name}")),
        None => unreachable!("only the built-in profile is implicit"),
    };

    let prefix = format!("agent-{profile_name}-");
    let running = backend
        .tmux_sessions()
        .iter()
        .filter(|n| n.starts_with(&prefix))
        .count();
    if running >= max_parallel {
        return Err(format!(
            "profile {profile_name} already runs {running} of {max_parallel} sessions"
        ));
    }
    if let Some(free) = backend.free_bytes()
        && free < MIN_FREE_BYTES
    {
        return Err(format!(
            "only {:.1} GiB memory free; not starting another agent",
            free as f64 / (1024.0 * 1024.0 * 1024.0)
        ));
    }

    let started = backend.start(
        &repo_path,
        &plan,
        task,
        &StartOptions {
            new_worktree,
            mode: Mode::Dispatched {
                parent_run_id: parent_run_id.to_string(),
            },
            profile: Some(profile),
        },
    )?;

    let session = format!("agent-{profile_name}-{}", &started.session_id[..8]);
    let meta = Meta {
        plan_id: plan.id.clone(),
        task_id: task.id.clone(),
        run_id: started.run_id.clone(),
    };
    if let Err(e) = backend.launch(&session, &started.cwd, &started.command, &meta) {
        // The run and claim exist already: give both back.
        if let Some(run) = &started.run_id {
            let _ = backend.release_task(&plan.id, &task.id, run);
            let _ = backend.ack_run(&plan.id, run, "abandoned");
        }
        return Err(e);
    }
    Ok(json!({
        "sessionId": started.session_id,
        "runId": started.run_id,
        "tmuxSession": session,
        "attach": backend.attach_command(&session),
        "cwd": started.cwd,
    }))
}

pub fn stop(backend: &dyn Backend, args: &Value) -> Result<Value, String> {
    let id = args
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or("sessionId is required")?;
    let short: String = id.chars().take(8).collect();
    if short.len() < 8 {
        return Err("sessionId must be the id start_task_session returned".into());
    }
    let suffix = format!("-{short}");
    let name = backend
        .tmux_sessions()
        .into_iter()
        .find(|n| n.starts_with("agent-") && n.ends_with(&suffix))
        .ok_or_else(|| format!("no agent session for {id}"))?;
    let meta = backend.meta(&name);
    backend.kill(&name)?;
    let mut released = false;
    if let Some(Meta {
        plan_id,
        task_id,
        run_id: Some(run),
    }) = meta
    {
        let _ = backend.ack_run(&plan_id, &run, "abandoned");
        released = backend.release_task(&plan_id, &task_id, &run).is_ok();
        // Release leaves the status alone: put an unfinished task back.
        if let Ok(plan) = backend.plan_detail(&plan_id)
            && plan
                .tasks
                .iter()
                .any(|t| t.id == task_id && t.status == "in_progress")
        {
            let _ = backend.reset_task(&plan_id, &task_id);
        }
    }
    Ok(json!({ "stopped": name, "claimReleased": released }))
}

/// The app: its config, API client, tmux server and memory sampler.
pub struct Live;

impl Live {
    fn client() -> crate::fubbik::FubbikClient {
        let config =
            crate::config::AppConfig::load_from(&crate::config::path()).unwrap_or_default();
        crate::fubbik::FubbikClient::new(config.fubbik_url())
    }

    fn server() -> crate::tmux::Server {
        crate::tmux::Server::fubbik()
    }
}

const META_OPTION: &str = "@fubbik_agent";

impl Backend for Live {
    fn allowed(&self) -> bool {
        crate::config::AppConfig::load_from(&crate::config::path())
            .is_ok_and(|c| c.allow_agent_sessions)
    }

    fn capabilities(&self) -> Result<Vec<String>, String> {
        Self::client().capabilities()
    }

    fn profiles(&self) -> Result<Vec<AgentProfileView>, String> {
        Self::client().agent_profiles()
    }

    fn plan_detail(&self, plan_id: &str) -> Result<PlanDetail, String> {
        Self::client().plan_detail(plan_id)
    }

    fn free_bytes(&self) -> Option<u64> {
        let s = crate::system::stats();
        s.at.map(|_| s.mem_total.saturating_sub(s.mem_used))
    }

    fn tmux_sessions(&self) -> Vec<String> {
        crate::tmux::sessions(&Self::server())
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    fn start(
        &self,
        repo: &Path,
        plan: &PlanDetail,
        task: &Task,
        opts: &StartOptions,
    ) -> Result<Started, String> {
        crate::agent_task::start(&Self::client(), repo, plan, task, opts)
    }

    fn launch(&self, name: &str, cwd: &Path, command: &str, meta: &Meta) -> Result<(), String> {
        if !crate::tmux::available() {
            return Err("tmux is not installed".into());
        }
        let server = Self::server();
        let created = crate::tmux::create(&server, name, cwd, name, Some(command));
        let value = format!(
            "{}|{}|{}",
            meta.plan_id,
            meta.task_id,
            meta.run_id.as_deref().unwrap_or("")
        );
        // The meta is what lets stop clean up: without it the launch failed.
        let result = created.and_then(|()| {
            crate::tmux::command(&server, &["set-option", "-t", name, META_OPTION, &value])
                .map(|_| ())
        });
        if result.is_err() {
            let _ = crate::tmux::kill(&server, name);
        }
        result
    }

    fn meta(&self, name: &str) -> Option<Meta> {
        let out = crate::tmux::command(
            &Self::server(),
            &["show-options", "-v", "-t", name, META_OPTION],
        )
        .ok()?;
        let mut parts = out.trim().split('|');
        let (plan, task, run) = (parts.next()?, parts.next()?, parts.next()?);
        Some(Meta {
            plan_id: plan.to_string(),
            task_id: task.to_string(),
            run_id: (!run.is_empty()).then(|| run.to_string()),
        })
    }

    fn kill(&self, name: &str) -> Result<(), String> {
        crate::tmux::kill(&Self::server(), name)
    }

    fn release_task(&self, plan_id: &str, task_id: &str, run_id: &str) -> Result<(), String> {
        Self::client().release_task(plan_id, task_id, run_id)
    }

    fn ack_run(&self, plan_id: &str, run_id: &str, status: &str) -> Result<(), String> {
        Self::client().ack_run(plan_id, run_id, status)
    }

    fn reset_task(&self, plan_id: &str, task_id: &str) -> Result<(), String> {
        Self::client().set_task_status(plan_id, task_id, "pending")
    }

    fn attach_command(&self, name: &str) -> String {
        crate::tmux_runs::attach_command(name)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct Stub {
        allowed: bool,
        capabilities: Result<Vec<String>, String>,
        profiles: Vec<AgentProfileView>,
        sessions: Vec<String>,
        free: Option<u64>,
        launch_error: Option<String>,
        calls: RefCell<Vec<String>>,
        task_status: String,
        task_profile: Option<String>,
    }

    impl Stub {
        fn new() -> Self {
            Stub {
                allowed: true,
                capabilities: Ok(vec!["plans".into(), "coordination".into()]),
                profiles: vec![AgentProfileView {
                    name: "sonnet".into(),
                    command: "claude --session-id {session_id}".into(),
                    max_parallel: 2,
                }],
                sessions: vec![],
                free: Some(8 * 1024 * 1024 * 1024),
                launch_error: None,
                calls: RefCell::new(vec![]),
                task_status: "in_progress".into(),
                task_profile: None,
            }
        }
        fn called(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl Backend for Stub {
        fn allowed(&self) -> bool {
            self.allowed
        }
        fn capabilities(&self) -> Result<Vec<String>, String> {
            self.capabilities.clone()
        }
        fn profiles(&self) -> Result<Vec<AgentProfileView>, String> {
            Ok(self.profiles.clone())
        }
        fn plan_detail(&self, plan_id: &str) -> Result<PlanDetail, String> {
            Ok(PlanDetail {
                id: plan_id.into(),
                title: "Plan".into(),
                tasks: vec![Task {
                    id: "t1".into(),
                    title: "Do it".into(),
                    status: self.task_status.clone(),
                    agent_profile: self.task_profile.clone(),
                    ..Default::default()
                }],
                ..Default::default()
            })
        }
        fn free_bytes(&self) -> Option<u64> {
            self.free
        }
        fn tmux_sessions(&self) -> Vec<String> {
            self.sessions.clone()
        }
        fn start(
            &self,
            _: &Path,
            _: &PlanDetail,
            _: &Task,
            opts: &StartOptions,
        ) -> Result<Started, String> {
            self.calls.borrow_mut().push(format!(
                "start {:?} {}",
                opts.mode,
                opts.profile.as_ref().map_or("-", |p| p.name.as_str())
            ));
            Ok(Started {
                cwd: PathBuf::from("/wt"),
                command: "claude".into(),
                session_id: "abcdef12-0000-4000-8000-000000000000".into(),
                run_id: Some("run-1".into()),
            })
        }
        fn launch(&self, name: &str, _: &Path, _: &str, _: &Meta) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("launch {name}"));
            self.launch_error.clone().map_or(Ok(()), Err)
        }
        fn meta(&self, _: &str) -> Option<Meta> {
            Some(Meta {
                plan_id: "p1".into(),
                task_id: "t1".into(),
                run_id: Some("run-1".into()),
            })
        }
        fn kill(&self, name: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("kill {name}"));
            Ok(())
        }
        fn release_task(&self, p: &str, t: &str, r: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("release {p} {t} {r}"));
            Ok(())
        }
        fn ack_run(&self, p: &str, r: &str, status: &str) -> Result<(), String> {
            self.calls
                .borrow_mut()
                .push(format!("ack {p} {r} {status}"));
            Ok(())
        }
        fn reset_task(&self, p: &str, t: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("reset {p} {t}"));
            Ok(())
        }
        fn attach_command(&self, name: &str) -> String {
            format!("tmux attach -t {name}")
        }
    }

    fn repos() -> Vec<Value> {
        vec![json!({ "name": "app", "path": "/x/app" })]
    }

    fn args(profile: &str) -> Value {
        json!({ "repo": "app", "planId": "p1", "taskId": "t1", "parentRunId": "root", "profile": profile })
    }

    #[test]
    fn start_refused_when_setting_off() {
        let stub = Stub {
            allowed: false,
            ..Stub::new()
        };
        let err = start(&stub, &repos(), &args("sonnet")).unwrap_err();
        assert_eq!(
            err,
            "starting agent sessions is off: turn on Settings → Allow agents to start sessions"
        );
        assert!(stub.called().is_empty());
    }

    #[test]
    fn start_refused_when_coordination_off() {
        let stub = Stub {
            capabilities: Ok(vec!["plans".into()]),
            ..Stub::new()
        };
        let err = start(&stub, &repos(), &args("sonnet")).unwrap_err();
        assert_eq!(err, "the coordination feature is off on this fubbik server");
        let stub = Stub {
            capabilities: Err("connection refused".into()),
            ..Stub::new()
        };
        assert_eq!(
            start(&stub, &repos(), &args("sonnet")).unwrap_err(),
            "connection refused"
        );
        assert!(stub.called().is_empty());
    }

    #[test]
    fn start_refused_for_human_profile() {
        let err = start(&Stub::new(), &repos(), &args("human")).unwrap_err();
        assert!(err.contains("humans are not dispatched"), "{err}");
        let stub = Stub {
            task_profile: Some("human".into()),
            ..Stub::new()
        };
        let mut a = args("x");
        a.as_object_mut().unwrap().remove("profile");
        let err = start(&stub, &repos(), &a).unwrap_err();
        assert!(err.contains("humans are not dispatched"), "{err}");
        assert!(stub.called().is_empty());
    }

    #[test]
    fn start_uses_task_profile_then_builtin_claude() {
        let mut a = args("x");
        a.as_object_mut().unwrap().remove("profile");
        let stub = Stub {
            task_profile: Some("sonnet".into()),
            ..Stub::new()
        };
        start(&stub, &repos(), &a).unwrap();
        assert!(stub.called()[0].ends_with("sonnet"), "{:?}", stub.called());
        let stub = Stub::new();
        start(&stub, &repos(), &a).unwrap();
        assert!(stub.called()[0].ends_with("claude"), "{:?}", stub.called());
    }

    #[test]
    fn start_refused_for_unknown_profile() {
        let err = start(&Stub::new(), &repos(), &args("gpt")).unwrap_err();
        assert_eq!(err, "unknown agent profile: gpt");
    }

    #[test]
    fn start_refused_at_max_parallel() {
        let stub = Stub {
            sessions: vec![
                "agent-sonnet-aaaaaaaa".into(),
                "agent-sonnet-bbbbbbbb".into(),
            ],
            ..Stub::new()
        };
        let err = start(&stub, &repos(), &args("sonnet")).unwrap_err();
        assert_eq!(err, "profile sonnet already runs 2 of 2 sessions");
        assert!(stub.called().is_empty());
    }

    #[test]
    fn start_refused_when_memory_is_low() {
        let stub = Stub {
            free: Some(1_610_612_736),
            ..Stub::new()
        };
        let err = start(&stub, &repos(), &args("sonnet")).unwrap_err();
        assert_eq!(err, "only 1.5 GiB memory free; not starting another agent");
    }

    #[test]
    fn start_without_profile_uses_builtin_claude_with_default_limit() {
        let stub = Stub {
            sessions: vec![
                "agent-claude-aaaaaaaa".into(),
                "agent-claude-bbbbbbbb".into(),
                "agent-claude-cccccccc".into(),
            ],
            ..Stub::new()
        };
        let mut a = args("x");
        a.as_object_mut().unwrap().remove("profile");
        let err = start(&stub, &repos(), &a).unwrap_err();
        assert_eq!(err, "profile claude already runs 3 of 3 sessions");
    }

    #[test]
    fn failed_launch_releases_claim_and_abandons_run() {
        let stub = Stub {
            launch_error: Some("tmux: not found".into()),
            ..Stub::new()
        };
        let err = start(&stub, &repos(), &args("sonnet")).unwrap_err();
        assert_eq!(err, "tmux: not found");
        let calls = stub.called();
        assert!(
            calls.contains(&"release p1 t1 run-1".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"ack p1 run-1 abandoned".to_string()),
            "{calls:?}"
        );
    }

    #[test]
    fn start_returns_session_and_run() {
        let stub = Stub::new();
        let out = start(&stub, &repos(), &args("sonnet")).unwrap();
        assert_eq!(out["sessionId"], "abcdef12-0000-4000-8000-000000000000");
        assert_eq!(out["runId"], "run-1");
        assert_eq!(out["tmuxSession"], "agent-sonnet-abcdef12");
        assert_eq!(out["cwd"], "/wt");
        assert!(stub.called()[0].contains("Dispatched"));
    }

    #[test]
    fn stop_kills_session_abandons_run_and_releases_claim() {
        let stub = Stub {
            sessions: vec![
                "agent-sonnet-abcdef12".into(),
                "agent-sonnet-99999999".into(),
            ],
            ..Stub::new()
        };
        let out = stop(
            &stub,
            &json!({ "sessionId": "abcdef12-0000-4000-8000-000000000000" }),
        )
        .unwrap();
        assert_eq!(out["stopped"], "agent-sonnet-abcdef12");
        assert_eq!(
            stub.called(),
            vec![
                "kill agent-sonnet-abcdef12",
                "ack p1 run-1 abandoned",
                "release p1 t1 run-1",
                "reset p1 t1"
            ]
        );
    }

    #[test]
    fn stop_leaves_a_task_that_moved_on() {
        let stub = Stub {
            sessions: vec!["agent-sonnet-abcdef12".into()],
            task_status: "review".into(),
            ..Stub::new()
        };
        stop(
            &stub,
            &json!({ "sessionId": "abcdef12-0000-4000-8000-000000000000" }),
        )
        .unwrap();
        assert!(!stub.called().iter().any(|c| c.starts_with("reset")));
    }
}
