//! The workspaces, as far as the bar shows them.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: u8,
    pub windows: usize,
    /// The name of the screen that shows it.
    pub output: Option<String>,
    /// Whether a window there asks for attention.
    pub urgent: bool,
}

/// Reads the answer to `GetWorkspaces`. Entries that make no sense are left out.
pub fn parse(answer: &Value) -> Vec<Workspace> {
    let entries = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    let parse_one = |entry: &Value| {
        Some(Workspace {
            id: entry["id"].as_u64()?.try_into().ok()?,
            windows: entry["windows"].as_u64()?.try_into().ok()?,
            output: entry["output"].as_str().map(str::to_owned),
            urgent: entry["urgent"].as_bool().unwrap_or(false),
        })
    };
    entries.iter().filter_map(parse_one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn answers_are_read_and_nonsense_is_left_out() {
        let answer = json!([
            {"id": 1, "windows": 2, "active": true, "output": "DP-1", "urgent": false},
            {"id": 2, "windows": 0, "output": null},
            {"id": 300, "windows": 0},
            {"windows": 1},
            7,
        ]);
        let workspaces = parse(&answer);
        assert_eq!(workspaces.len(), 2);
        assert_eq!(workspaces[0].output.as_deref(), Some("DP-1"));
        assert_eq!((workspaces[1].id, workspaces[1].windows), (2, 0));
        assert_eq!(parse(&json!(null)), []);
        assert_eq!(parse(&json!({"id": 1})), []);
    }
}
