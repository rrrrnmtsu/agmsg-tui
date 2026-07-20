use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tokio::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug)]
pub struct ScriptRunner {
    scripts_dir: PathBuf,
}

impl ScriptRunner {
    pub fn new(scripts_dir: impl Into<PathBuf>) -> Self {
        Self {
            scripts_dir: scripts_dir.into(),
        }
    }

    pub async fn send(
        &self,
        team: &str,
        from: &str,
        to: &str,
        body: &str,
    ) -> Result<CommandResult> {
        self.run(
            "send.sh",
            [
                OsStr::new(team),
                OsStr::new(from),
                OsStr::new(to),
                OsStr::new(body),
            ],
        )
        .await
    }

    pub async fn mark_recipient_read(&self, team: &str, recipient: &str) -> Result<CommandResult> {
        // inbox.sh が既読化の正規エントリポイント。TUIはDBへUPDATEしない。
        self.run(
            "inbox.sh",
            [
                OsStr::new(team),
                OsStr::new(recipient),
                OsStr::new("--quiet"),
            ],
        )
        .await
    }

    pub async fn mark_team_read(&self, team: &str, recipients: &[String]) -> Result<CommandResult> {
        let mut combined_stdout = String::new();
        let mut combined_stderr = String::new();
        for recipient in recipients {
            let result = self.mark_recipient_read(team, recipient).await?;
            combined_stdout.push_str(&result.stdout);
            combined_stderr.push_str(&result.stderr);
            if !result.success {
                return Ok(CommandResult {
                    success: false,
                    exit_code: result.exit_code,
                    stdout: combined_stdout,
                    stderr: combined_stderr,
                });
            }
        }
        Ok(CommandResult {
            success: true,
            exit_code: Some(0),
            stdout: combined_stdout,
            stderr: combined_stderr,
        })
    }

    async fn run<I, S>(&self, script: &str, args: I) -> Result<CommandResult>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let script_path = self.scripts_dir.join(script);
        ensure_script_exists(&script_path)?;
        let output = Command::new("bash")
            .arg(&script_path)
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .with_context(|| format!("{} を実行できません", script_path.display()))?;
        Ok(CommandResult {
            success: output.status.success(),
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

fn ensure_script_exists(path: &Path) -> Result<()> {
    anyhow::ensure!(path.is_file(), "scriptが見つかりません: {}", path.display());
    Ok(())
}
