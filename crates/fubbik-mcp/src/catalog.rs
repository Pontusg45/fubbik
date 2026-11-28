//! The tool catalog: names, descriptions and input schemas served by `tools/list`.

use serde_json::{Value, json};

use crate::tool_groups;

pub(crate) fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

pub fn tools() -> Vec<Value> {
    let mut tools = vec![
        tool(
            "search_chunks",
            "Search the fubbik knowledge base for chunks",
            object(
                json!({
                    "query": {"type":"string"}, "spaceId": {"type":"string"},
                    "tags": {"type":"string"}, "limit": {"type":"integer", "minimum":1}
                }),
                &[],
            ),
        ),
        tool(
            "whoami",
            "Show this MCP server's scope: default space, agent label, git branch, joined board run, working directory",
            object(json!({}), &[]),
        ),
        tool(
            "bind_branch_overlay",
            "Create a knowledge overlay bound to the current space and git branch. Afterwards update_chunk calls from this branch are written to the overlay instead of the base chunk (the response says writtenToFeature), and reads from this branch see them; other branches and main are unaffected. Opt-in: nothing is bound until you call this. Merge the feature (POST /api/features/{id}/merge) when the branch lands.",
            object(
                json!({
                    "spaceId": {"type":"string"},
                    "name": {"type":"string"},
                    "description": {"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "get_chunk",
            "Get full details for a chunk, including its current `version` (pass it as expectedVersion to update_chunk)",
            object(json!({"id":{"type":"string"}}), &["id"]),
        ),
        tool(
            "create_chunk",
            "Create a knowledge chunk. By default the chunk is created with origin \"ai\" (a draft awaiting human review); pass origin \"human\" only when a person asked for it to be created already approved.",
            object(
                json!({
                    "title":{"type":"string"}, "content":{"type":"string"}, "type":{"type":"string"},
                    "tags":{"type":"array","items":{"type":"string"}}, "spaceId":{"type":"string"},
                    "updateTag":{"type":"string"},
                    "origin":{"type":"string","enum":["ai","human"],"description":"Defaults to \"ai\" (draft, needs review)."}
                }),
                &["title", "content"],
            ),
        ),
        tool(
            "get_conventions",
            "Get convention-related chunks",
            object(json!({"spaceId":{"type":"string"}}), &[]),
        ),
        tool(
            "get_requirements",
            "Get requirements for a space",
            object(
                json!({
                    "spaceId":{"type":"string"}, "status":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "update_chunk",
            "Update a knowledge chunk directly. For substantive title/content edits to an existing chunk prefer propose_chunk_update, which goes through review instead of overwriting. Pass expectedVersion (the `version` from get_chunk) so a concurrent edit is detected: on a conflict error, re-read the chunk with get_chunk, merge your change into the latest content, and retry with the new version.",
            object(
                json!({
                    "id":{"type":"string"}, "title":{"type":"string"}, "content":{"type":"string"},
                    "type":{"type":"string"}, "rationale":{"type":"string"}, "updateTag":{"type":"string"},
                    "expectedVersion":{"type":"integer","minimum":1,"description":"The chunk version you read (get_chunk -> version). The update is rejected with a conflict if the chunk changed since."}
                }),
                &["id"],
            ),
        ),
        tool(
            "list_updates",
            "List tagged knowledge updates",
            object(
                json!({
                    "tag":{"type":"string"}, "spaceId":{"type":"string"},
                    "agent":{"type":"string","description":"Only updates written by this agent label"}
                }),
                &["tag"],
            ),
        ),
        tool(
            "propose_chunk_update",
            "Propose a chunk update for review",
            object(
                json!({
                    "chunkId":{"type":"string"}, "changes":{"type":"object"}, "reason":{"type":"string"}
                }),
                &["chunkId", "changes"],
            ),
        ),
        tool(
            "search_vocabulary",
            "Search controlled vocabulary",
            object(
                json!({
                    "spaceId":{"type":"string"}, "category":{"type":"string"}
                }),
                &["spaceId"],
            ),
        ),
        tool(
            "sync_claude_md",
            "Generate CLAUDE.md content from tagged chunks",
            object(
                json!({"tag":{"type":"string"}, "spaceId":{"type":"string"}}),
                &[],
            ),
        ),
        tool(
            "get_context",
            "Retrieve context for a plan, concept, or file",
            object(
                json!({
                    "planId":{"type":"string"}, "concept":{"type":"string"},
                    "filePath":{"type":"string"}, "maxTokens":{"type":"integer","minimum":1},
                    "spaceId":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "get_context_for_task",
            "Get tightly scoped context for a task within a plan",
            object(
                json!({
                    "planId":{"type":"string"}, "taskId":{"type":"string"},
                    "maxTokens":{"type":"integer","minimum":1}
                }),
                &["planId", "taskId"],
            ),
        ),
        tool(
            "create_context_snapshot",
            "Freeze context into a persistent snapshot",
            object(
                json!({
                    "planId":{"type":"string"}, "taskId":{"type":"string"},
                    "filePaths":{"type":"array","items":{"type":"string"}},
                    "concept":{"type":"string"}, "maxTokens":{"type":"integer","minimum":1},
                    "spaceId":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "get_context_snapshot",
            "Retrieve a frozen context snapshot",
            object(json!({"snapshotId":{"type":"string"}}), &["snapshotId"]),
        ),
        tool(
            "list_requirements",
            "List requirements with optional filters",
            object(
                json!({
                    "status":{"type":"string"}, "priority":{"type":"string"},
                    "spaceId":{"type":"string"}, "search":{"type":"string"}
                }),
                &[],
            ),
        ),
        tool(
            "create_requirement",
            "Create a requirement with Given/When/Then steps",
            object(
                json!({
                    "title":{"type":"string"}, "description":{"type":"string"},
                    "priority":{"type":"string","enum":["must","should","could","wont"]},
                    "steps":{"type":"array","minItems":1,"items": requirement_step_schema()},
                    "spaceId":{"type":"string"}
                }),
                &["title", "steps"],
            ),
        ),
        tool(
            "update_requirement_status",
            "Update a requirement status",
            object(
                json!({
                    "requirementId":{"type":"string"},
                    "status":{"type":"string","enum":["passing","failing","untested"]}
                }),
                &["requirementId", "status"],
            ),
        ),
        tool(
            "suggest_requirements",
            "Get knowledge context for suggesting requirements",
            object(
                json!({"focus":{"type":"string"}, "spaceId":{"type":"string"}}),
                &[],
            ),
        ),
        tool(
            "create_requirements_batch",
            "Create multiple requirements and resolve their use cases",
            object(
                json!({
                    "requirements":{
                        "type":"array", "minItems":1, "maxItems":50,
                        "items":{
                            "type":"object", "additionalProperties":false,
                            "properties":{
                                "title":{"type":"string"}, "description":{"type":"string"},
                                "steps":{"type":"array","minItems":1,"items":requirement_step_schema()},
                                "priority":{"type":"string","enum":["must","should","could","wont"]},
                                "useCaseId":{"type":"string"}, "useCaseName":{"type":"string"},
                                "parentUseCaseName":{"type":"string"}
                            },
                            "required":["title","steps"]
                        }
                    },
                    "spaceId":{"type":"string"}
                }),
                &["requirements"],
            ),
        ),
        tool(
            "add_task",
            "Add a quick task for tracking",
            object(
                json!({"title":{"type":"string"}, "description":{"type":"string"}}),
                &["title"],
            ),
        ),
        tool("list_tasks", "List open tasks", object(json!({}), &[])),
        tool(
            "complete_task",
            "Complete a task",
            object(
                json!({"taskId":{"type":"string"}, "note":{"type":"string"}}),
                &["taskId"],
            ),
        ),
    ];
    tools.extend(tool_groups::coordination::definitions());
    tools.extend(tool_groups::plan::definitions());
    tools.extend(tool_groups::matrix::definitions());
    tools
}

pub(crate) fn requirement_step_schema() -> Value {
    object(
        json!({
            "keyword":{"type":"string","enum":["given","when","then","and","but"]},
            "text":{"type":"string"}
        }),
        &["keyword", "text"],
    )
}

pub(crate) fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input_schema })
}
