//! `read_skill` tool: loads a workspace skill's full markdown on demand.
//! The engine runs its output through `enforce_output_budget` / `OutputVault`.

use std::env;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use serde_json::Value;
use tacet_core::skills::load_skill;
use tacet_core::tool::{Tool, ToolSpec};

#[derive(Default)]
pub struct ReadSkillTool(Option<PathBuf>);

impl ReadSkillTool {
    /// Binds the tool to an explicit workspace root (otherwise current dir at call time).
    pub fn in_dir(root: impl Into<PathBuf>) -> Self {
        Self(Some(root.into()))
    }
}

impl Tool for ReadSkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_skill",
            short_description: "Load a .tacet/skills/*.md skill by name on demand.",
            parameters_json_schema: r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("Invalid JSON: {e}"))?;
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "Missing 'name' parameter".to_string())?;
            let root = match &self.0 {
                Some(root) => root.clone(),
                None => {
                    env::current_dir().map_err(|e| format!("Cannot resolve workspace root: {e}"))?
                }
            };
            load_skill(&root, name)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(label: &str) -> PathBuf {
        let root = env::temp_dir().join(format!("tacet-read-skill-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".tacet/skills")).unwrap();
        root
    }

    #[tokio::test]
    async fn read_skill_executes_and_rejects_traversal() {
        let root = temp_dir("execute");
        let content = "---\nname: review\n---\n# Review\n\nRead the diff carefully.\n";
        fs::write(root.join(".tacet/skills/review.md"), content).unwrap();
        let tool = ReadSkillTool::in_dir(&root);

        let out = tool.execute_raw(r#"{"name":"review"}"#).await.unwrap();
        assert_eq!(out, content);
        for args in [r#"{"name":"../outside"}"#, r#"{"name":".."}"#] {
            let err = tool.execute_raw(args).await.unwrap_err();
            assert!(err.contains("Invalid skill name"), "args={args}, err={err}");
        }
        let err = tool.execute_raw(r#"{"name":"absent"}"#).await.unwrap_err();
        assert!(err.contains("not found"), "err: {err}");
        let _ = fs::remove_dir_all(&root);
    }
}
