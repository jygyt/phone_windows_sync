use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactInfo {
    pub name: String,
    pub path: String,
    pub mtime: u64,
    #[serde(default)]
    pub content: String,
}

impl ArtifactInfo {
    pub fn load_content(&self) -> String {
        if !self.content.is_empty() {
            return self.content.clone();
        }
        fs::read_to_string(&self.path)
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnContext {
    pub user_request: String,
    pub latest_response: String,
    pub artifacts: Vec<ArtifactInfo>,
}

pub fn strip_user_request_tags(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let start_tag = "<USER_REQUEST>";
    let end_tag = "</USER_REQUEST>";
    if let Some(s_idx) = raw.find(start_tag) {
        let after = &raw[s_idx + start_tag.len()..];
        if let Some(e_idx) = after.find(end_tag) {
            return after[..e_idx].trim().to_string();
        }
    }
    raw.trim().to_string()
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<Value>(trimmed).ok()
            }
        })
        .collect()
}

fn lookup_full_content(transcript_path: &Path, step_index: Option<i64>) -> Option<String> {
    let target_idx = step_index?;
    let full_path = transcript_path.with_file_name("transcript_full.jsonl");
    if !full_path.is_file() {
        return None;
    }
    for entry in read_jsonl(&full_path).into_iter().rev() {
        if entry.get("step_index").and_then(|v| v.as_i64()) == Some(target_idx) {
            if let Some(c) = entry.get("content").and_then(|v| v.as_str()) {
                return Some(c.trim().to_string());
            }
        }
    }
    None
}

fn discover_artifacts_recursive(base: &Path, current: &Path, out: &mut Vec<ArtifactInfo>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let dir_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(dir_name, ".system_generated" | "scratch" | "browser_sandbox") {
                continue;
            }
            discover_artifacts_recursive(base, &path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            let mtime = fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("artifact.md")
                .to_string();
            out.push(ArtifactInfo {
                name,
                path: path.to_string_lossy().to_string(),
                mtime,
                content: String::new(),
            });
        }
    }
}

pub fn extract_turn_context(
    transcript_path: &str,
    artifact_dir: &str,
    fallback_user_input: &str,
) -> TurnContext {
    let mut user_req = strip_user_request_tags(fallback_user_input);
    let mut latest_resp = String::new();

    if !transcript_path.trim().is_empty() {
        let t_path = Path::new(transcript_path);
        let entries = read_jsonl(t_path);

        if user_req.is_empty() {
            for item in entries.iter().rev() {
                if item.get("type").and_then(|v| v.as_str()) == Some("USER_INPUT") {
                    if let Some(c) = item.get("content").and_then(|v| v.as_str()) {
                        let cleaned = strip_user_request_tags(c);
                        if !cleaned.is_empty() {
                            user_req = cleaned;
                            break;
                        }
                    }
                }
            }
        }

        for item in entries.iter().rev() {
            if item.get("type").and_then(|v| v.as_str()) == Some("PLANNER_RESPONSE") {
                if let Some(c) = item.get("content").and_then(|v| v.as_str()) {
                    if !c.trim().is_empty() {
                        let is_truncated = item
                            .get("truncated_fields")
                            .and_then(|v| v.as_array())
                            .map(|arr| arr.iter().any(|x| x.as_str() == Some("content")))
                            .unwrap_or(false);
                        if is_truncated {
                            latest_resp =
                                lookup_full_content(t_path, item.get("step_index").and_then(|v| v.as_i64()))
                                    .unwrap_or_else(|| c.trim().to_string());
                        } else {
                            latest_resp = c.trim().to_string();
                        }
                        break;
                    }
                }
            }
        }
    }

    let mut artifacts = Vec::new();
    if !artifact_dir.trim().is_empty() {
        let a_dir = Path::new(artifact_dir);
        if a_dir.is_dir() {
            discover_artifacts_recursive(a_dir, a_dir, &mut artifacts);
            artifacts.sort_by(|a, b| b.mtime.cmp(&a.mtime));
        }
    }

    TurnContext {
        user_request: user_req,
        latest_response: latest_resp,
        artifacts,
    }
}
