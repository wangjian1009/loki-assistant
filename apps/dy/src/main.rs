mod api;
mod download;
mod session;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;
use zeroize::Zeroizing;

use api::{Api, AuthRequired};
use session::Session;

#[derive(Parser)]
#[command(version, about = "搜索并下载抖音 MAX 视频")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 用已登录的账号搜索视频
    Search {
        #[arg(value_name = "KEYWORD", value_parser = parse_keyword)]
        keyword: String,
        /// 页码，从 1 开始
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
        #[arg(long, value_enum, default_value_t = SearchFormat::Table)]
        format: SearchFormat,
    },
    /// 保存当前会话有权下载的完整视频
    Download {
        #[arg(value_name = "VIDEO_ID", value_parser = parse_id)]
        id: String,
        /// 输出文件，默认为当前目录下的 <VIDEO_ID>.mp4
        #[arg(short, long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// 管理登录会话
    Auth {
        #[command(subcommand)]
        action: Auth,
    },
}

#[derive(Subcommand)]
enum Auth {
    /// 登录并保存会话
    Login {
        #[arg(long, value_name = "ACCOUNT")]
        username: Option<String>,
    },
    /// 查询账号会话状态
    Status,
    /// 删除本机保存的会话
    Logout,
}

#[derive(Clone, Copy, ValueEnum)]
enum SearchFormat {
    Table,
    Json,
}

#[derive(Serialize)]
struct SearchPage {
    page: u32,
    next_page: Option<u32>,
    items: Vec<Video>,
}

#[derive(Serialize)]
struct Video {
    id: String,
    title: String,
    author: Option<String>,
    duration_seconds: Option<u64>,
}

fn parse_keyword(input: &str) -> Result<String, &'static str> {
    let input = input.trim();
    if input.is_empty() {
        return Err("关键词不能为空");
    }
    Ok(input.to_owned())
}

fn parse_id(input: &str) -> Result<String, &'static str> {
    if !input.bytes().all(|c| c.is_ascii_digit()) || !input.parse::<u64>().is_ok_and(|id| id > 0) {
        return Err("视频 ID 必须是有效的正整数");
    }
    Ok(input.to_owned())
}

fn require_session() -> Result<Session> {
    Session::load()?.ok_or_else(|| AuthRequired.into())
}

fn write_search(out: &mut impl Write, result: SearchPage, format: SearchFormat) -> Result<()> {
    match format {
        SearchFormat::Json => {
            serde_json::to_writer(&mut *out, &result)?;
            writeln!(out)?;
        }
        SearchFormat::Table => {
            writeln!(out, "视频 ID\t标题\t作者\t时长（秒）")?;
            for video in result.items {
                let title = video.title.replace(char::is_control, " ");
                let author = video
                    .author
                    .as_deref()
                    .unwrap_or("-")
                    .replace(char::is_control, " ");
                let duration = video
                    .duration_seconds
                    .map_or_else(|| "-".to_owned(), |seconds| seconds.to_string());
                writeln!(out, "{}\t{title}\t{author}\t{duration}", video.id)?;
            }
        }
    }
    Ok(())
}

fn run(command: Command) -> Result<()> {
    match command {
        Command::Search {
            keyword,
            page,
            format,
        } => {
            let session = require_session()?;
            let result = Api::new()?.search(&session, &keyword, page)?;
            write_search(&mut io::stdout().lock(), result, format)?;
        }
        Command::Download { id, output } => {
            let output = output.unwrap_or_else(|| PathBuf::from(format!("{id}.mp4")));
            download::ensure_available(&output)?;
            let session = Session::load()?;
            let api = Api::new()?;
            let url = api.download_url(session.as_ref(), &id)?;
            download::save(url, &output)?;
            writeln!(io::stdout().lock(), "{}", output.display())?;
        }
        Command::Auth {
            action: Auth::Login { username },
        } => {
            let username = match username {
                Some(username) => username,
                None => rpassword::prompt_password("账号：").context("无法从终端读取账号")?,
            };
            let username = username.trim();
            anyhow::ensure!(!username.is_empty(), "账号不能为空");
            let password =
                Zeroizing::new(rpassword::prompt_password("密码：").context("无法从终端读取密码")?);
            anyhow::ensure!(!password.is_empty(), "密码不能为空");
            let api = Api::new()?;
            let session = api.login(username, &password)?;
            if !api.authenticated(&session)? {
                return Err(AuthRequired.into());
            }
            session.save()?;
            writeln!(io::stdout().lock(), "authenticated")?;
        }
        Command::Auth {
            action: Auth::Status,
        } => {
            let status = match Session::load()? {
                None => "guest",
                Some(session) if Api::new()?.authenticated(&session)? => "authenticated",
                Some(_) => "expired",
            };
            writeln!(io::stdout().lock(), "{status}")?;
            if status == "expired" {
                return Err(AuthRequired.into());
            }
        }
        Command::Auth {
            action: Auth::Logout,
        } => Session::delete()?,
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            if error.is::<AuthRequired>() || error.is::<api::LoginRejected>() {
                ExitCode::from(3)
            } else if error.is::<api::DownloadForbidden>() {
                ExitCode::from(4)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
