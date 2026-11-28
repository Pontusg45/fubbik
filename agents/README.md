# agents/

Agent material for this repo: skills, slash commands and MCP config.

| Location | What it holds | Edit by hand? |
| --- | --- | --- |
| `agents/` | Skills, commands and MCP config that you write | Yes |
| `.agents/skills/` | Installed third-party skills, managed by `npx skills` and `skills-lock.json` | No |
| `.claude/` | Symlinks only, pointing into `agents/` (by `fk agents link`) and `.agents/skills/` (by `npx skills`) | No |
| `.kiro/skills/` | Symlinks into `.agents/skills/` for Kiro, managed by `npx skills` | No |

To add or remove a third-party skill, use `npx skills add <source>` / `npx skills remove <name>`; it updates `.agents/skills/`, the
`.claude/` and `.kiro/` links and `skills-lock.json` together.

## Generic vs project material

- `agents/skills/` holds generic, shippable skills that make sense in any fork.
- `agents/project/` holds material specific to this repository (for example `agents/project/skills/fubbik-dev`). A fork replaces it with its own.

## Skills in `agents/skills/`

- `build-knowledge-system`: build a full knowledge base from a codebase.
- `fubbik-board`: the Plan board protocol for root and worker agents (join, `claim_next_task`, `waitSeconds` long-poll, handoffs, `ack_board`) and the orchestrator playbook (profiles, `assign_task`, review gate, `start_task_session`, rollup). The general `fubbik` skill is installed globally, not in this repo; point it at `fubbik-board` for multi-agent work.

## Adding a skill

1. Create `agents/skills/<name>/SKILL.md` (generic) or `agents/project/skills/<name>/SKILL.md` (project-specific), with `name` and `description` frontmatter.
2. Run `fk agents link`. It replaces the manual `ln -s` steps: it creates relative symlinks in `.claude/skills/`, repoints stale ones, and prunes dangling links into `agents/`. Use `--dry-run` to preview.

`fk agents link` never touches third-party links into `.agents/skills/`, `.claude/worktrees` or `.claude/settings*.json`, and refuses to replace a real file or directory.

Slash commands live in `agents/commands/`, exposed through the `.claude/commands` symlink. MCP config lives in `agents/mcp/`.

Subagents go in `agents/subagents/` and hooks in `agents/hooks/`. Both are created the first time something goes in them.
