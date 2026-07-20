use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "agmsg-tui", version, about = "agmsg terminal user interface")]
pub struct Cli {
    /// messages.db のパス
    #[arg(long)]
    pub db: Option<PathBuf>,

    /// team config ディレクトリ
    #[arg(long)]
    pub teams_dir: Option<PathBuf>,

    /// agmsg scripts ディレクトリ
    #[arg(long)]
    pub scripts_dir: Option<PathBuf>,

    /// agmsg-audit のパス
    #[arg(long)]
    pub audit_script: Option<PathBuf>,

    /// Markdown report の保存先
    #[arg(long)]
    pub report_dir: Option<PathBuf>,

    /// 実DBを読み取り専用で検査し、team数を出力して終了する
    #[arg(long)]
    pub diagnose: bool,

    /// 80x24 のメモリ内端末へ初回描画して終了する
    #[arg(long, hide = true)]
    pub startup_probe: bool,
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub db: PathBuf,
    pub teams_dir: PathBuf,
    pub scripts_dir: PathBuf,
    pub audit_script: PathBuf,
    pub report_dir: PathBuf,
    pub state_file: PathBuf,
}

impl Paths {
    pub fn from_cli(cli: &Cli) -> Result<Self> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .context("HOME が設定されていません")?;
        let skill_dir = home.join(".agents/skills/agmsg");

        Ok(Self {
            db: cli
                .db
                .clone()
                .or_else(|| env::var_os("AGMSG_DB").map(PathBuf::from))
                .unwrap_or_else(|| skill_dir.join("db/messages.db")),
            teams_dir: cli
                .teams_dir
                .clone()
                .or_else(|| env::var_os("AGMSG_TEAMS_DIR").map(PathBuf::from))
                .unwrap_or_else(|| skill_dir.join("teams")),
            scripts_dir: cli
                .scripts_dir
                .clone()
                .or_else(|| env::var_os("AGMSG_SCRIPTS_DIR").map(PathBuf::from))
                .unwrap_or_else(|| skill_dir.join("scripts")),
            audit_script: cli
                .audit_script
                .clone()
                .or_else(|| env::var_os("AGMSG_AUDIT").map(PathBuf::from))
                .unwrap_or_else(|| home.join("bin/agmsg-audit")),
            report_dir: cli
                .report_dir
                .clone()
                .or_else(|| env::var_os("AGMSG_REPORT_DIR").map(PathBuf::from))
                .unwrap_or_else(|| home.join("tmp")),
            state_file: home.join(".config/agmsg-tui/state.json"),
        })
    }
}
