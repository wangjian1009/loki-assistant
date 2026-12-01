use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use reqwest::Url;

pub fn ensure_available(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => anyhow::bail!("目标文件已存在：{}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("无法检查目标路径 {}", path.display())),
    }
}

pub fn save(url: Url, output: &Path) -> Result<()> {
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temp = tempfile::Builder::new()
        .prefix(".dy-")
        .suffix(".mp4")
        .tempfile_in(parent)
        .with_context(|| format!("无法在 {} 创建临时文件", parent.display()))?;

    eprintln!("正在保存完整视频…");
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-y",
            "-rw_timeout",
            "15000000",
            "-protocol_whitelist",
            "https,tls,tcp,crypto",
            "-i",
        ])
        .arg(url.as_str())
        .args(["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy", "-f", "mp4"])
        .arg(temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("无法启动 ffmpeg，请确认它已加入 PATH")?;
    anyhow::ensure!(status.success(), "ffmpeg 下载或封装失败（{status}）");
    anyhow::ensure!(temp.as_file().metadata()?.len() > 0, "视频文件为空");
    temp.as_file().sync_all()?;
    temp.persist_noclobber(output)
        .with_context(|| format!("无法保存到 {}", output.display()))?;
    Ok(())
}
