//! Text rendering of API responses for tool results.

use serde_json::{Value, json};

use crate::args::optional_string;

pub(crate) fn context_text(value: Value) -> String {
    match value {
        Value::String(text) => text,
        Value::Object(object) => object
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

pub(crate) fn collect_chunk_ids(chunks: &[Value], ids: &mut Vec<String>) {
    ids.extend(chunks.iter().filter_map(|chunk| {
        chunk
            .get("chunkId")
            .and_then(Value::as_str)
            .map(str::to_string)
    }));
}

pub(crate) fn json_scalar(value: &Value, field: &str) -> String {
    match value.get(field) {
        Some(Value::String(value)) => value.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn format_snapshot(data: &Value) -> String {
    let chunks = data
        .get("chunks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut lines = vec![
        format!("# Context Snapshot: {}", json_scalar(data, "id")),
        format!(
            "> Created: {} | Tokens: {} | Chunks: {}",
            json_scalar(data, "createdAt"),
            json_scalar(data, "tokenCount"),
            chunks.len()
        ),
        String::new(),
    ];
    for chunk in chunks {
        lines.push(format!(
            "## {} [{}]",
            json_scalar(chunk, "title"),
            json_scalar(chunk, "type")
        ));
        if let Some(content) = optional_string(chunk, "content").filter(|value| !value.is_empty()) {
            lines.extend([String::new(), content.to_string()]);
        }
        if let Some(rationale) =
            optional_string(chunk, "rationale").filter(|value| !value.is_empty())
        {
            lines.extend([String::new(), format!("**Rationale:** {rationale}")]);
        }
        lines.push(String::new());
    }
    lines.join("\n").trim_end().to_string()
}

pub(crate) fn format_suggestion_context(data: &Value, focus: Option<&str>) -> String {
    let mut lines = vec!["# Knowledge Base Context for Requirement Suggestions".to_string()];
    if let Some(focus) = focus {
        lines.extend([String::new(), format!("**Focus area:** {focus}")]);
    }
    lines.extend([String::new(), "## Existing Requirements".into()]);
    for use_case in array_field(data, "useCases") {
        lines.extend([
            String::new(),
            format!("### {}", json_scalar(use_case, "name")),
        ]);
        for requirement in array_field(use_case, "requirements") {
            lines.push(format!(
                "- [{}] {}",
                json_scalar(requirement, "status"),
                json_scalar(requirement, "title")
            ));
        }
    }
    let ungrouped = array_field(data, "ungroupedRequirements");
    if !ungrouped.is_empty() {
        lines.extend([String::new(), "### Ungrouped".into()]);
        for requirement in ungrouped {
            lines.push(format!(
                "- [{}] {}",
                json_scalar(requirement, "status"),
                json_scalar(requirement, "title")
            ));
        }
    }

    let gaps = array_field(data, "coverageGaps");
    if !gaps.is_empty() {
        lines.extend([
            String::new(),
            "## Uncovered Chunks (no requirements linked)".into(),
            String::new(),
        ]);
        for gap in gaps {
            lines.push(format!(
                "- {} ({})",
                json_scalar(gap, "title"),
                json_scalar(gap, "id")
            ));
        }
    }

    let health = data.get("healthIssueCounts").unwrap_or(&Value::Null);
    lines.extend([
        String::new(),
        "## Knowledge Health".into(),
        String::new(),
        format!(
            "- Orphan chunks (no connections): {}",
            json_scalar(health, "orphan")
        ),
        format!(
            "- Stale chunks (>30 days old, neighbors updated): {}",
            json_scalar(health, "stale")
        ),
        format!(
            "- Thin chunks (<100 chars): {}",
            json_scalar(health, "thin")
        ),
    ]);

    let relevant = array_field(data, "relevantChunks");
    if !relevant.is_empty() {
        lines.extend([String::new(), "## Relevant Chunks".into()]);
        for chunk in relevant {
            lines.extend([
                String::new(),
                format!(
                    "### {} ({})",
                    json_scalar(chunk, "title"),
                    json_scalar(chunk, "id")
                ),
                json_scalar(chunk, "content"),
            ]);
        }
    }

    lines.extend([
        String::new(),
        "---".into(),
        String::new(),
        "Based on this context, suggest new requirements organized into use cases.".into(),
        "For each requirement, provide: title, Given/When/Then steps, priority, and which use case it belongs to.".into(),
        "When ready, call `create_requirements_batch` to create the approved requirements.".into(),
    ]);
    lines.join("\n")
}

pub(crate) fn format_created_requirements(data: &Value) -> String {
    let mut lines = vec![format!(
        "# Created {} Requirements",
        json_scalar(data, "created")
    )];
    let use_cases = array_field(data, "useCasesCreated");
    if !use_cases.is_empty() {
        lines.extend([
            String::new(),
            format!(
                "**Use cases auto-created:** {}",
                use_cases
                    .iter()
                    .map(|use_case| json_scalar(use_case, "name"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ]);
    }
    lines.extend([
        String::new(),
        "## Requirements Created".into(),
        String::new(),
    ]);
    for requirement in array_field(data, "requirements") {
        lines.push(format!(
            "- {} ({})",
            json_scalar(requirement, "title"),
            json_scalar(requirement, "id")
        ));
    }
    lines.join("\n")
}

pub(crate) fn array_field<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(crate) fn text_result(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

pub(crate) fn conventions(value: Value) -> Value {
    let tags = [
        "convention",
        "conventions",
        "pattern",
        "patterns",
        "standard",
        "standards",
        "guideline",
        "guidelines",
        "rule",
        "rules",
        "best-practice",
        "best-practices",
    ];
    let chunks = value
        .get("chunks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Value::Array(
        chunks
            .into_iter()
            .filter(|chunk| {
                chunk.get("rationale").is_some_and(|value| !value.is_null())
                    || chunk
                        .get("tags")
                        .and_then(Value::as_array)
                        .is_some_and(|chunk_tags| {
                            chunk_tags.iter().any(|tag| {
                                tag.get("name").and_then(Value::as_str).is_some_and(|name| {
                                    tags.contains(&name.to_lowercase().as_str())
                                })
                            })
                        })
            })
            .collect(),
    )
}

pub(crate) fn filter_vocabulary(mut value: Value, category: Option<&str>) -> Value {
    let Some(category) = category else {
        return value;
    };
    let Some(entries) = value.get_mut("entries").and_then(Value::as_array_mut) else {
        return value;
    };
    entries.retain(|entry| {
        entry
            .get("category")
            .and_then(Value::as_str)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(category))
    });
    value
}
