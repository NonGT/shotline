//! `shotline mcp`: the CLI's commands as MCP tools over stdio. Each call runs this same binary as a
//! child process in the project folder, so tools print exactly what the commands print and nothing
//! can read the MCP stream from stdin.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ProgressNotificationParam, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use shotline_core::Project;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use shotline_tools::{CO_DIRECTOR, NOT_CONFIRMED, Plan, plan, tools};

type Reply = Result<CallToolResult, ErrorData>;

#[derive(Clone)]
pub struct Server {
    project: Arc<Mutex<Option<PathBuf>>>,
    exe: PathBuf,
}

pub fn serve(project: Option<PathBuf>) -> Result<()> {
    let start = match project {
        Some(dir) => Some(Project::open(&dir)?.root),
        None => Project::discover(&std::env::current_dir()?)
            .ok()
            .map(|p| p.root),
    };
    let server = Server {
        project: Arc::new(Mutex::new(start)),
        exe: std::env::current_exe()?,
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let running = server.serve(rmcp::transport::stdio()).await?;
            running.waiting().await?;
            Ok(())
        })
}

fn text(s: impl Into<String>) -> Reply {
    Ok(CallToolResult::success(vec![ContentBlock::text(s)]))
}

fn refuse(s: impl Into<String>) -> Reply {
    Ok(CallToolResult::error(vec![ContentBlock::text(s)]))
}

impl Server {
    fn dir(&self) -> Option<PathBuf> {
        self.project.lock().unwrap().clone()
    }

    /// Runs `shotline <args>` in the open project. Lines it prints go out as progress if the
    /// client asked for it. `answer` is what to type at a confirmation prompt.
    async fn cli(
        &self,
        args: Vec<String>,
        answer: Option<&str>,
        ctx: &RequestContext<RoleServer>,
    ) -> Reply {
        let Some(dir) = self.dir() else {
            return refuse("no project is open; call open_project or init first");
        };
        self.exec(&dir, args, answer, ctx).await
    }

    async fn exec(
        &self,
        dir: &std::path::Path,
        args: Vec<String>,
        answer: Option<&str>,
        ctx: &RequestContext<RoleServer>,
    ) -> Reply {
        let fail =
            |e: std::io::Error| ErrorData::internal_error(format!("running shotline: {e}"), None);
        let mut child = tokio::process::Command::new(&self.exe)
            .args(&args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(fail)?;
        let mut stdin = child.stdin.take().unwrap();
        if let Some(a) = answer {
            stdin
                .write_all(format!("{a}\n").as_bytes())
                .await
                .map_err(fail)?;
        }
        drop(stdin);
        let mut err = String::new();
        let mut stderr = child.stderr.take().unwrap();
        let err_task = async { stderr.read_to_string(&mut err).await };
        let token = ctx.meta.get_progress_token();
        let out_task = async {
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut out = String::new();
            let mut n = 0.0;
            while let Some(line) = lines.next_line().await? {
                if let Some(t) = &token {
                    n += 1.0;
                    let _ = ctx
                        .peer
                        .notify_progress(
                            ProgressNotificationParam::new(t.clone(), n).with_message(line.clone()),
                        )
                        .await;
                }
                out.push_str(&line);
                out.push('\n');
            }
            Ok::<_, std::io::Error>(out)
        };
        let (out, e) = tokio::join!(out_task, err_task);
        let out = out.map_err(fail)?;
        e.map_err(fail)?;
        let status = child.wait().await.map_err(fail)?;
        let mut all = out;
        if !err.trim().is_empty() {
            all.push_str(&err);
        }
        if status.success() {
            text(all.trim_end().to_string())
        } else {
            refuse(all.trim_end().to_string())
        }
    }
}

impl Server {
    async fn carry_out(&self, plan: Plan, ctx: &RequestContext<RoleServer>) -> Reply {
        match plan {
            Plan::Init { dir, args } => {
                let here = std::env::current_dir()
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                let r = self.exec(&here, args, None, ctx).await?;
                if r.is_error != Some(true) {
                    *self.project.lock().unwrap() = Some(here.join(&dir));
                }
                Ok(r)
            }
            Plan::Open { dir } => match Project::open(std::path::Path::new(&dir)) {
                Ok(proj) => {
                    let msg = format!("{} in {}", proj.config.name, proj.root.display());
                    *self.project.lock().unwrap() = Some(proj.root);
                    text(msg)
                }
                Err(e) => refuse(e.to_string()),
            },
            Plan::Run { args, spend: None } => self.cli(args, None, ctx).await,
            Plan::Run {
                args,
                spend: Some(confirm),
            } => self.spend(args, confirm, ctx).await,
        }
    }

    /// Without `confirm`, answers no at the prompt so the reply is the price and nothing else.
    /// Budgets are checked when the money is reserved, before anything runs.
    async fn spend(
        &self,
        mut args: Vec<String>,
        confirm: bool,
        ctx: &RequestContext<RoleServer>,
    ) -> Reply {
        if confirm {
            args.push("--yes".into());
            return self.cli(args, None, ctx).await;
        }
        let r = self.cli(args, Some("n"), ctx).await?;
        if r.is_error == Some(true) {
            return Ok(r);
        }
        let mut content = r.content;
        content.push(ContentBlock::text(NOT_CONFIRMED));
        Ok(CallToolResult::success(content))
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(rmcp::model::Implementation::new(
                "shotline",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(CO_DIRECTOR)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            tools().into_iter().map(mcp_tool).collect(),
        ))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        tools().into_iter().find(|t| t.name == name).map(mcp_tool)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request
            .arguments
            .map(serde_json::Value::Object)
            .unwrap_or(serde_json::Value::Null);
        let plan = match plan(&request.name, args) {
            Ok(p) => p,
            Err(e) => return Ok(refuse(e)?.into()),
        };
        Ok(self.carry_out(plan, &ctx).await?.into())
    }
}

fn mcp_tool(t: shotline_tools::ToolDef) -> Tool {
    Tool::new(t.name, t.about, Arc::new(t.schema))
}
