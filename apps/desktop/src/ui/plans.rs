//! The Plans tab as a board: one plan at a time, its tasks in columns by
//! status. Cards show dependencies, acceptance criteria (a checklist you can
//! tick), who holds the task, and what it has cost; they move between
//! columns, start an agent, and open their timeline.

use gpui::{AnyElement, Context, FontWeight, Hsla, IntoElement, SharedString, div, prelude::*, px};

use super::palette::Command;
use super::widgets::{button, disabled_button, muted, pill, progress};
use super::{Tab, Workspace};
use crate::activity;
use crate::fubbik::{PlanDetail, Task};
use crate::model::Status;
use crate::theme;

pub fn task_color(status: &str) -> Hsla {
    match status {
        "done" => theme::status(Status::Running),
        "in_progress" => theme::accent(),
        "review" => theme::status(Status::External),
        "blocked" => theme::status(Status::Degraded),
        "skipped" => theme::status(Status::Stopped),
        _ => theme::text_muted(),
    }
}

/// Columns, left to right, and the statuses each one shows.
pub(super) const COLUMNS: [(&str, &[&str]); 5] = [
    ("Pending", &["pending"]),
    ("In progress", &["in_progress"]),
    ("Review", &["review"]),
    ("Blocked", &["blocked"]),
    ("Done", &["done", "skipped"]),
];

/// Where ◀ / ▶ move a task from each status.
pub fn neighbours(status: &str) -> (Option<&'static str>, Option<&'static str>) {
    match status {
        "pending" => (None, Some("in_progress")),
        "in_progress" => (Some("pending"), Some("done")),
        "review" => (Some("in_progress"), Some("done")),
        "blocked" => (Some("pending"), Some("in_progress")),
        "done" | "skipped" => (Some("in_progress"), None),
        _ => (None, None),
    }
}

/// A move button's label: where the task goes, in plain words.
fn move_label(from: &str, to: &str, back: bool) -> String {
    match (from, to) {
        ("blocked", "pending") => "Unblock".into(),
        ("done" | "skipped", "in_progress") => "Reopen".into(),
        (_, to) => format!("{} {}", if back { "◀" } else { "▶" }, to.replace('_', " ")),
    }
}

/// A plan's tasks by board column, in display order.
pub fn columns(plan: &PlanDetail) -> Vec<Vec<Task>> {
    COLUMNS
        .iter()
        .map(|(_, statuses)| {
            plan.tasks
                .iter()
                .filter(|t| statuses.contains(&t.status.as_str()))
                .cloned()
                .collect()
        })
        .collect()
}

/// Dependencies of `task` that are not done yet.
pub fn open_dependencies<'a>(plan: &'a PlanDetail, task: &Task) -> Vec<&'a Task> {
    task.depends_on
        .iter()
        .filter_map(|id| plan.tasks.iter().find(|t| t.id == *id))
        .filter(|t| !matches!(t.status.as_str(), "done" | "skipped"))
        .collect()
}

impl Workspace {
    /// The plan the board shows: the chosen one, else the first in
    /// progress, else the first.
    pub(super) fn board_plan_detail(&self, repo: usize) -> Option<PlanDetail> {
        let Some(Ok(knowledge)) = self.repos.get(repo)?.knowledge.as_ref() else {
            return None;
        };
        self.board_plan
            .as_ref()
            .and_then(|id| knowledge.plan_details.iter().find(|p| p.id == *id))
            .or_else(|| {
                knowledge
                    .plan_details
                    .iter()
                    .find(|p| p.status == "in_progress")
            })
            .or_else(|| knowledge.plan_details.first())
            .cloned()
    }

    pub(super) fn render_plans(&self, repo: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let knowledge = match self.knowledge_or_notice(repo) {
            Ok(k) => k,
            Err(notice) => return notice,
        };
        if knowledge.plan_details.is_empty() {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().child("No open plans in this space"))
                .child(muted("Create one with `fubbik plan create`, the MCP `create_plan` tool, or the web app."))
                .child(div().flex().child(button("plans-web", "Open plans in fubbik").on_click(cx.listener(
                    |this, _, _, cx| this.run(Command::OpenWeb("/plans".into()), cx),
                ))))
                .into_any_element();
        }
        // The chosen plan, else the first in progress, else the first.
        let plan = self
            .board_plan
            .as_ref()
            .and_then(|id| knowledge.plan_details.iter().find(|p| p.id == *id))
            .or_else(|| {
                knowledge
                    .plan_details
                    .iter()
                    .find(|p| p.status == "in_progress")
            })
            .unwrap_or(&knowledge.plan_details[0]);

        let chips: Vec<_> =
            knowledge
                .plan_details
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let id = p.id.clone();
                    // Skipped counts as finished, as the Done column shows it.
                    let done = p
                        .tasks
                        .iter()
                        .filter(|t| matches!(t.status.as_str(), "done" | "skipped"))
                        .count();
                    let title: String = if p.title.chars().count() > 26 {
                        format!("{}…", p.title.chars().take(25).collect::<String>())
                    } else {
                        p.title.clone()
                    };
                    button(
                        ("plan-chip", i),
                        format!("{title} {done}/{}", p.tasks.len()),
                    )
                    .when(p.id == plan.id, |b| {
                        b.border_color(theme::accent()).bg(theme::surface_hover())
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run(Command::SelectPlan(id.clone()), cx)
                    }))
                })
                .collect();
        let plan_id = plan.id.clone();
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .children(chips)
            .child(div().flex_1())
            .child(
                button(
                    "plan-start-next",
                    format!(
                        "Start next ready task ({})",
                        super::keymap::keys_for("start_next_task")
                            .map(|k| super::keymap::pretty(&k))
                            .unwrap_or_default()
                    ),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.start_next_task(cx);
                    cx.notify();
                })),
            )
            .child(
                button("plan-open-web", "Open in fubbik").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.run(Command::OpenWeb(format!("/plans/{plan_id}")), cx)
                    },
                )),
            );

        let mut columns = Vec::new();
        for (col, &(title, statuses)) in COLUMNS.iter().enumerate() {
            let tasks: Vec<&Task> = plan
                .tasks
                .iter()
                .filter(|t| statuses.contains(&t.status.as_str()))
                .collect();
            // Done folds to a count until opened.
            let folded = statuses.contains(&"done") && !self.board_done_open && !tasks.is_empty();
            let mut cards: Vec<AnyElement> = tasks
                .iter()
                .enumerate()
                .filter(|_| !folded)
                .map(|(row, task)| {
                    self.task_card(
                        repo,
                        plan,
                        task,
                        self.tab == Tab::Plans && self.board_cursor == Some((col, row)),
                        cx,
                    )
                })
                .collect();
            if tasks.is_empty() {
                cards.push(div().px_1().child(muted("No tasks")).into_any_element());
            }
            if statuses.contains(&"done") && !tasks.is_empty() {
                cards.push(
                    div()
                        .id("board-done-toggle")
                        .px_1()
                        .text_xs()
                        .text_color(theme::accent())
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.board_done_open = !this.board_done_open;
                            cx.notify();
                        }))
                        .child(if folded {
                            format!("Show {} finished", tasks.len())
                        } else {
                            "Hide finished".to_string()
                        })
                        .into_any_element(),
                );
            }
            columns.push(
                div()
                    .id(("board-col", col))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(220.))
                    // Long columns scroll on their own.
                    .max_h(px(620.))
                    .overflow_y_scroll()
                    .gap_2()
                    .p_2()
                    .rounded_lg()
                    .bg(theme::input())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_1()
                            .child(
                                div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(task_color(statuses[0])),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.to_uppercase()),
                            )
                            .child(muted(tasks.len().to_string())),
                    )
                    .children(cards),
            );
        }
        let done = plan.tasks.iter().filter(|t| t.status == "done").count() as i64;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(header)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(plan.title.clone()),
                    )
                    .child(pill(
                        plan.status.replace('_', " "),
                        task_color(&plan.status),
                    ))
                    .child(progress(done, plan.tasks.len() as i64)),
            )
            .when(plan.tasks.is_empty(), |d| {
                let id = plan.id.clone();
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(muted("This plan has no tasks yet."))
                        .child(button("plan-add-task", "Add tasks in fubbik").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.run(Command::OpenWeb(format!("/plans/{id}")), cx)
                            }),
                        )),
                )
            })
            // Narrow windows scroll the board sideways.
            .child(
                div()
                    .id("board")
                    .flex()
                    .gap_3()
                    .items_start()
                    .overflow_x_scroll()
                    .children(columns),
            )
            .into_any_element()
    }

    fn task_card(
        &self,
        repo: usize,
        plan: &PlanDetail,
        task: &Task,
        highlighted: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = |name: &str| SharedString::from(format!("card-{name}-{}", task.id));
        let blockers = open_dependencies(plan, task);
        let unblocks = plan
            .tasks
            .iter()
            .filter(|t| t.depends_on.contains(&task.id))
            .count();
        let holder = self.task_holder(repo, &plan.id, &task.id);
        let effort = self.task_effort(repo, &plan.id, task);
        let met = task.acceptance.iter().filter(|(_, done)| *done).count();

        let mut lines: Vec<String> = Vec::new();
        if !blockers.is_empty() {
            lines.push(match blockers.as_slice() {
                [one] => format!("waits on {}", one.title),
                many => format!("waits on {} tasks", many.len()),
            });
        }
        if unblocks > 0 {
            lines.push(format!("unblocks {unblocks}"));
        }
        if let Some((run, _)) = &holder {
            lines.push(format!("held by {}", run.handle));
        }
        if effort.sessions > 0 || effort.since.is_some() {
            let mut parts = Vec::new();
            if let Some(since) = effort.since {
                parts.push(format!(
                    "{} in progress",
                    activity::short_age(activity::now() - since)
                ));
            }
            if effort.sessions > 0 {
                parts.push(format!("{} session(s)", effort.sessions));
            }
            if effort.tokens > 0 {
                parts.push(format!("{}k tokens", effort.tokens / 1000));
            }
            lines.push(parts.join(" · "));
        }

        let (back, forward) = neighbours(&task.status);
        let mut actions = div().flex().flex_wrap().gap_1();
        if let Some(to) = back {
            let (p, t) = (plan.id.clone(), task.id.clone());
            actions = actions.child(
                button(key("back"), move_label(&task.status, to, true)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.run(
                            Command::SetTaskStatus {
                                plan: p.clone(),
                                task: t.clone(),
                                status: to,
                            },
                            cx,
                        )
                    },
                )),
            );
        }
        if let Some(to) = forward {
            let (p, t) = (plan.id.clone(), task.id.clone());
            actions = actions.child(
                button(key("forward"), move_label(&task.status, to, false)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.run(
                            Command::SetTaskStatus {
                                plan: p.clone(),
                                task: t.clone(),
                                status: to,
                            },
                            cx,
                        )
                    },
                )),
            );
        }
        if matches!(task.status.as_str(), "pending" | "in_progress") {
            let (p, t) = (plan.id.clone(), task.id.clone());
            actions = actions.child(button(key("block"), "Block").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.run(
                        Command::SetTaskStatus {
                            plan: p.clone(),
                            task: t.clone(),
                            status: "blocked",
                        },
                        cx,
                    )
                },
            )));
        }
        if task.status == "pending" && (holder.is_some() || !blockers.is_empty()) {
            // Not startable now; the line above says why.
            actions = actions.child(disabled_button(key("start"), "Start"));
        }
        if task.status == "pending" && holder.is_none() && blockers.is_empty() {
            let (p, t) = (plan.id.clone(), task.id.clone());
            actions = actions.child(button(key("start"), "Start").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.run(
                        Command::StartTask {
                            repo,
                            plan: p.clone(),
                            task: t.clone(),
                            new_worktree: true,
                            background: false,
                        },
                        cx,
                    )
                },
            )));
        }
        let (p, t) = (plan.id.clone(), task.id.clone());
        actions = actions.child(button(key("timeline"), "Timeline").on_click(cx.listener(
            move |this, _, _, cx| {
                this.run(
                    Command::TaskTimeline {
                        repo,
                        plan: p.clone(),
                        task: t.clone(),
                    },
                    cx,
                )
            },
        )));

        let open = self.open_checklist.as_deref() == Some(task.id.as_str());
        let checklist = (!task.acceptance.is_empty()).then(|| {
            let toggle_id = task.id.clone();
            let summary = div()
                .id(key("criteria"))
                .cursor_pointer()
                .text_xs()
                .text_color(if met == task.acceptance.len() {
                    theme::status(Status::Running)
                } else {
                    theme::text_muted()
                })
                .hover(|d| d.text_color(theme::text()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run(Command::ToggleChecklist(toggle_id.clone()), cx)
                }))
                .child(format!(
                    "{} {met}/{} criteria",
                    if open { "▾" } else { "▸" },
                    task.acceptance.len()
                ));
            let mut items = Vec::new();
            if open {
                for (i, (text, done)) in task.acceptance.iter().enumerate() {
                    let (p, t) = (plan.id.clone(), task.id.clone());
                    items.push(
                        div()
                            .id(SharedString::from(format!("criterion-{}-{i}", task.id)))
                            .flex()
                            .gap_1p5()
                            .cursor_pointer()
                            .text_xs()
                            .hover(|d| d.bg(theme::surface_hover()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run(
                                    Command::ToggleCriterion {
                                        repo,
                                        plan: p.clone(),
                                        task: t.clone(),
                                        index: i,
                                    },
                                    cx,
                                )
                            }))
                            .child(if *done { "☑" } else { "☐" })
                            .child(text.clone()),
                    );
                }
            }
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(summary)
                .children(items)
        });
        let all_met =
            !task.acceptance.is_empty() && met == task.acceptance.len() && task.status != "done";

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(if blockers.is_empty() {
                theme::border()
            } else {
                theme::status(Status::Degraded).opacity(0.5)
            })
            .bg(theme::surface())
            .when(highlighted, |d| {
                d.border_color(theme::accent()).bg(theme::surface_hover())
            })
            .relative()
            .overflow_hidden()
            // The status color down the card's left edge.
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(3.))
                    .bg(task_color(&task.status)),
            )
            .pl_3()
            .shadow(theme::card_shadow())
            .when(task.status == "done", |d| d.opacity(0.6))
            .child(div().text_sm().line_clamp(2).child(task.title.clone()))
            .children(lines.into_iter().map(super::widgets::muted_line))
            .children(checklist)
            .when(all_met, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(theme::status(Status::Running))
                        .child("All criteria met"),
                )
            })
            .child(actions)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, status: &str, depends_on: &[&str]) -> Task {
        Task {
            id: id.into(),
            title: id.to_uppercase(),
            status: status.into(),
            depends_on: depends_on.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn open_dependencies_ignore_finished_ones() {
        // Given
        let plan = PlanDetail {
            tasks: vec![
                task("a", "done", &[]),
                task("b", "in_progress", &[]),
                task("c", "pending", &["a", "b"]),
            ],
            ..Default::default()
        };

        // When
        let open = open_dependencies(&plan, &plan.tasks[2]);

        // Then
        assert_eq!(
            open.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["b"]
        );
    }

    #[test]
    fn neighbours_walk_the_board() {
        // Given
        let statuses = ["pending", "in_progress", "done", "review"];

        // When
        let moves: Vec<_> = statuses.iter().map(|s| neighbours(s)).collect();

        // Then
        assert_eq!(moves[0], (None, Some("in_progress")));
        assert_eq!(moves[1], (Some("pending"), Some("done")));
        assert_eq!(moves[2], (Some("in_progress"), None));
        assert_eq!(moves[3], (Some("in_progress"), Some("done")));
        assert!(COLUMNS.iter().any(|(_, s)| s.contains(&"review")));
    }
}
