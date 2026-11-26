//! Starting a Claude Code session on a plan task: an optional new worktree,
//! a board run keyed to the session id (decided here, passed to
//! `claude --session-id`), a claim on the task, and a first prompt built from
//! the task and its plan's fubbik context.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::fubbik::{FubbikClient, PlanDetail, Task, TaskLink};
use crate::worktree;

/// A random (v4) UUID, from `/dev/urandom`.
pub fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_err()
    {
        // Fallback: time and pid; unique enough for a client mutation id.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        bytes = (nanos ^ ((std::process::id() as u128) << 64)).to_le_bytes();
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// `task/<slug of the title>`, at most 48 characters.
pub fn branch_for(task: &Task) -> String {
    let mut slug = String::new();
    for c in task.title.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(40).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        format!("task/{}", &task.id.chars().take(8).collect::<String>())
    } else {
        format!("task/{slug}")
    }
}

pub struct Assignment<'a> {
    pub plan: &'a PlanDetail,
    pub task: &'a Task,
    /// None when the coordination board is off.
    pub run_id: Option<&'a str>,
    pub context: &'a str,
    pub mode: &'a Mode,
}

/// How a task session is driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// A person watches: the worker proposes a plan first.
    Interactive,
    /// Started by an orchestrator run: work autonomously, report to the parent.
    Dispatched { parent_run_id: String },
}

/// An agent profile from `GET /api/agent-profiles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfileView {
    pub name: String,
    pub command: String,
    /// Most sessions of this profile at once.
    pub max_parallel: usize,
}

#[derive(Debug, Clone)]
pub struct StartOptions {
    pub new_worktree: bool,
    pub mode: Mode,
    pub profile: Option<AgentProfileView>,
}

/// The profile's command with `{session_id}` and `{prompt_file}` filled in.
pub fn command_for(profile: &AgentProfileView, session_id: &str, prompt_file: &Path) -> String {
    profile
        .command
        .replace("{session_id}", session_id)
        .replace("{prompt_file}", &prompt_file.display().to_string())
}

pub fn build_prompt(a: &Assignment) -> String {
    let mut prompt = format!(
        "You are working on task \"{}\" of the fubbik plan \"{}\".\n\nPlan id: {}\nTask id: {}\n",
        a.task.title, a.plan.title, a.plan.id, a.task.id
    );
    if let Some(run) = a.run_id {
        prompt.push_str(&format!(
            "Board run id: {run} (this session is already joined to the plan's coordination board and the task is claimed for it).\n\
             Use the fubbik MCP tools: `read_board` to see the board, `write_board_entry` for progress notes, questions and handoffs, \
             and `update_board_task` to mark the task done when every acceptance criterion holds.\n"
        ));
    }
    if let Some(description) = &a.task.description {
        prompt.push_str(&format!("\n## Task\n\n{description}\n"));
    }
    if !a.task.acceptance.is_empty() {
        prompt.push_str("\n## Acceptance criteria\n\n");
        for (text, done) in &a.task.acceptance {
            prompt.push_str(&format!("- [{}] {text}\n", if *done { "x" } else { " " }));
        }
    }
    if !a.context.trim().is_empty() {
        prompt.push_str(&format!(
            "\n## Knowledge from fubbik for this plan\n\n{}\n",
            a.context.trim()
        ));
    }
    match a.mode {
        Mode::Interactive => prompt.push_str(
            "\nStart by reading the relevant code, then propose a short plan before changing anything.\n",
        ),
        Mode::Dispatched { parent_run_id } => prompt.push_str(&format!(
            "\nWork until every acceptance criterion holds; do not wait for approval. Ask questions with write_board_entry(kind=question, recipientRunId={parent_run_id}) and keep working on something else while you wait (read_board with waitSeconds). When finished, write a handoff entry (what changed, where, how you verified it) and move the task to review (or done if the plan has no review gate) with update_board_task, then finish: acknowledge your run as finished with ack_board. If changes are requested, the orchestrator will re-dispatch you.\n"
        )),
    }
    prompt
}

/// Where a task's session should run, and the command that starts it.
pub struct Started {
    pub cwd: PathBuf,
    pub command: String,
    pub session_id: String,
    pub run_id: Option<String>,
}

/// Everything after the click but the launch, blocking: the worktree, the
/// board run and claim, and the prompt file. The caller runs `command`.
pub fn start(
    client: &FubbikClient,
    repo: &Path,
    plan: &PlanDetail,
    task: &Task,
    opts: &StartOptions,
) -> Result<Started, String> {
    let cwd = if opts.new_worktree {
        // Main's commit now: a merged branch whose tip moved past it means
        // the task's work landed (see `worktree::task_merged`).
        let base_commit = worktree::head(repo).ok();
        let branch = branch_for(task);
        let path = worktree::create(repo, &branch)?;
        let link = TaskLink {
            branch: Some(branch),
            base_commit,
            worktree: Some(path.to_string_lossy().into_owned()),
            merged: false,
        };
        // Best effort: without it the task just is not closed automatically.
        let _ = client.set_task_link(&plan.id, task, &link);
        path
    } else {
        repo.to_path_buf()
    };
    let session_id = uuid_v4();
    let profile_name = opts.profile.as_ref().map_or("claude", |p| p.name.as_str());
    let handle = format!("{profile_name}-{}", &session_id[..8]);
    let metadata = json!({
        "source": "fubbik-desktop",
        "sessionId": session_id,
        "worktree": cwd.to_string_lossy(),
    });
    // The board is optional: with `coordination` off the session still starts.
    let parent = match &opts.mode {
        Mode::Interactive => None,
        Mode::Dispatched { parent_run_id } => Some(parent_run_id.as_str()),
    };
    // The run joins with the profile's name so the server accepts a task
    // assigned to that profile; interactive starts fall back to the task's.
    let capabilities: Vec<String> = match (&opts.profile, &task.agent_profile) {
        (Some(p), _) => vec![p.name.clone()],
        (None, Some(name)) => vec![name.clone()],
        (None, None) => Vec::new(),
    };
    let run_id = client
        .join_run(
            &plan.id,
            &handle,
            &session_id,
            metadata,
            parent,
            &capabilities,
        )
        .ok();
    let mut claimed = false;
    let mut after_join = || -> Result<String, String> {
        if let Some(run) = &run_id {
            client.claim_task(&plan.id, &task.id, run)?;
            claimed = true;
            let where_ = cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            client.transition_task(
                &plan.id,
                &task.id,
                run,
                "in_progress",
                &format!("Started from fubbik desktop in {where_}"),
            )?;
        }
        let context = client.context_for_plan(&plan.id).unwrap_or_default();
        let prompt = build_prompt(&Assignment {
            plan,
            task,
            run_id: run_id.as_deref(),
            context: &context,
            mode: &opts.mode,
        });

        let prompt_file = std::env::temp_dir().join(format!("fubbik-task-{session_id}.md"));
        std::fs::write(&prompt_file, prompt).map_err(|e| e.to_string())?;
        let command = match &opts.profile {
            Some(profile) => command_for(profile, &session_id, &prompt_file),
            None => format!(
                "claude --session-id {session_id} \"$(cat '{}')\"",
                prompt_file.display()
            ),
        };
        Ok(command)
    };
    let command = match after_join() {
        Ok(command) => command,
        Err(e) => {
            // Give back what the run took, so the task is not stuck claimed.
            if let Some(run) = &run_id {
                if claimed {
                    let _ = client.release_task(&plan.id, &task.id, run);
                }
                let _ = client.ack_run(&plan.id, run, "abandoned");
            }
            return Err(e);
        }
    };
    Ok(Started {
        cwd,
        command,
        session_id,
        run_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(title: &str) -> Task {
        Task {
            id: "t-123456789".into(),
            title: title.into(),
            description: Some("Make it prune.".into()),
            acceptance: vec![("Stale entries vanish".into(), false)],
            status: "pending".into(),
            ..Default::default()
        }
    }

    #[test]
    fn uuid_is_v4_shaped() {
        // Given
        let ids = [uuid_v4(), uuid_v4()];

        // When
        let parts: Vec<usize> = ids[0].split('-').map(str::len).collect();

        // Then
        assert_eq!(parts, [8, 4, 4, 4, 12]);
        assert_eq!(&ids[0][14..15], "4");
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn branch_slugs_the_title() {
        // Given
        let tasks = [task("Add worktree prune — & tests!"), task("???")];

        // When
        let branches: Vec<String> = tasks.iter().map(branch_for).collect();

        // Then
        assert_eq!(branches, ["task/add-worktree-prune-tests", "task/t-123456"]);
    }

    #[test]
    fn prompt_carries_ids_criteria_and_context() {
        // Given
        let plan = PlanDetail {
            id: "p1".into(),
            title: "Desktop".into(),
            status: "in_progress".into(),
            review_gate: false,
            tasks: vec![],
        };
        let task = task("Prune");

        // When
        let prompt = build_prompt(&Assignment {
            plan: &plan,
            task: &task,
            run_id: Some("r9"),
            context: "## Conventions\nUse AppError",
            mode: &Mode::Interactive,
        });

        // Then
        assert!(prompt.contains("Plan id: p1"));
        assert!(prompt.contains("Task id: t-123456789"));
        assert!(prompt.contains("Board run id: r9"));
        assert!(prompt.contains("- [ ] Stale entries vanish"));
        assert!(prompt.contains("Use AppError"));
    }

    #[test]
    fn prompt_without_board_skips_board_tools() {
        // Given
        let plan = PlanDetail::default();
        let task = task("Prune");

        // When
        let prompt = build_prompt(&Assignment {
            plan: &plan,
            task: &task,
            run_id: None,
            context: "",
            mode: &Mode::Interactive,
        });

        // Then
        assert!(!prompt.contains("update_board_task"));
    }

    fn prompt_in(mode: Mode) -> String {
        let plan = PlanDetail::default();
        let task = task("Prune");
        build_prompt(&Assignment {
            plan: &plan,
            task: &task,
            run_id: Some("r9"),
            context: "",
            mode: &mode,
        })
    }

    #[test]
    fn dispatched_prompt_reports_to_parent() {
        // When
        let prompt = prompt_in(Mode::Dispatched {
            parent_run_id: "parent-1".into(),
        });

        // Then
        assert!(prompt.contains("recipientRunId=parent-1"));
        assert!(prompt.contains("handoff"));
        assert!(prompt.ends_with(
            "and move the task to review (or done if the plan has no review gate) with update_board_task, then finish: acknowledge your run as finished with ack_board. If changes are requested, the orchestrator will re-dispatch you.\n"
        ));
        assert!(!prompt.contains("propose a short plan"));
    }

    #[test]
    fn interactive_prompt_unchanged() {
        // When
        let prompt = prompt_in(Mode::Interactive);

        // Then
        assert!(prompt.ends_with(
            "Start by reading the relevant code, then propose a short plan before changing anything.\n"
        ));
    }

    #[test]
    fn profile_command_substitutes_placeholders() {
        // Given
        let profile = AgentProfileView {
            name: "sonnet".into(),
            command: "claude --model sonnet --session-id {session_id} \"$(cat '{prompt_file}')\""
                .into(),
            max_parallel: 2,
        };

        // When
        let command = command_for(&profile, "s-1", Path::new("/tmp/p.md"));

        // Then
        assert_eq!(
            command,
            "claude --model sonnet --session-id s-1 \"$(cat '/tmp/p.md')\""
        );
    }
}
