//! Local Codex app-server transport for a desktop brain. A connection has one
//! active turn, so requests and approvals cannot cross into another chat.

use serde_json::{json, Value};
use std::{
  collections::VecDeque,
  path::PathBuf,
  process::Stdio,
  sync::{
    atomic::{AtomicU64, Ordering},
    Mutex, MutexGuard,
  },
  time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
  io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
  process::{Child, ChildStdin, ChildStdout, Command},
  sync::{mpsc::UnboundedSender, oneshot, Semaphore},
  time::timeout,
};

pub struct Turn {
  pub command: String,
  pub cwd: PathBuf,
  pub thread_id: Option<String>,
  pub prompt: String,
  pub model: Option<String>,
  pub mcp_url: String,
  pub mcp_token: String,
  pub images: Vec<String>,
}

type Reply = Result<(String, String), String>;
const SERVER_LIMIT: usize = 4;
const IDLE_TTL: Duration = Duration::from_secs(15 * 60);
const RPC_TIMEOUT: Duration = Duration::from_secs(45);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const IO_ERROR: &str = "Codex App Server 已断开，请检查 Codex 安装和登录状态";
static SLOTS: Semaphore = Semaphore::const_new(SERVER_LIMIT);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static GENERATION: AtomicU64 = AtomicU64::new(0);

struct Active {
  id: u64,
  thread: Option<String>,
  _stop: oneshot::Sender<()>,
}

struct Pool {
  active: Vec<Active>,
  idle: Vec<(u64, Server)>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool { active: Vec::new(), idle: Vec::new() });

fn pool() -> MutexGuard<'static, Pool> {
  POOL.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn shutdown() {
  // Dropping the active senders also wakes workers waiting on a model.
  let mut pool = pool();
  GENERATION.fetch_add(1, Ordering::SeqCst);
  pool.active.clear();
  pool.idle.clear();
}

struct Lease(u64);

impl Drop for Lease {
  fn drop(&mut self) {
    pool().active.retain(|entry| entry.id != self.0);
  }
}

impl Lease {
  fn take(turn: &Turn) -> Result<(Self, Option<Server>, oneshot::Receiver<()>), String> {
    let mut pool = pool();
    if turn.thread_id.is_some() && pool.active.iter().any(|e| e.thread == turn.thread_id) {
      return Err("该 Codex 话题仍在回复，请稍后再试".into());
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (stop, stopped) = oneshot::channel();
    pool.active.push(Active { id, thread: turn.thread_id.clone(), _stop: stop });
    let idle =
      pool.idle.iter().rposition(|(_, server)| server.command == turn.command && server.cwd == turn.cwd);
    let server = if let Some(i) = idle {
      Some(pool.idle.swap_remove(i).1)
    } else {
      if !pool.idle.is_empty() && pool.active.len() + pool.idle.len() > SERVER_LIMIT {
        pool.idle.remove(0);
      }
      None
    };
    Ok((Self(id), server, stopped))
  }

  fn recycle(&self, server: Server) {
    let id = self.0;
    let mut registry = pool();
    if registry.active.iter().any(|e| e.id == id) {
      registry.idle.push((id, server));
      tokio::spawn(async move {
        tokio::time::sleep(IDLE_TTL).await;
        pool().idle.retain(|(entry, _)| *entry != id);
      });
    }
  }
}

pub async fn run_turn(turn: Turn, progress: UnboundedSender<String>) -> Reply {
  validate_turn(&turn)?;
  let generation = GENERATION.load(Ordering::SeqCst);
  let permit = SLOTS.acquire().await.map_err(|_| IO_ERROR)?;
  let (lease, idle, shutdown) = Lease::take(&turn)?;
  if generation != GENERATION.load(Ordering::SeqCst) {
    return Err("Codex App Server 已关闭".into());
  }
  let (mut reply, receive) = oneshot::channel();
  // The caller cancels by dropping its future. Keep the worker alive long
  // enough to interrupt the turn, even when no more text is being streamed.
  tokio::spawn(async move {
    let _permit = permit;
    let mut server = match idle.and_then(|mut s| matches!(s.child.try_wait(), Ok(None)).then_some(s)) {
      Some(server) => server,
      _ => match Server::spawn(&turn) {
        Ok(server) => server,
        Err(error) => {
          let _ = reply.send(Err(error));
          return;
        }
      },
    };
    let result = tokio::select! {
      biased;
      _ = shutdown => Err("Codex App Server 已关闭".to_string()),
      _ = reply.closed() => Err("已取消 Codex 对话".to_string()),
      result = server.execute(turn, progress) => result,
    };
    if let Ok((id, _)) = &result {
      // A live subscription can keep stale MCP credentials. Release it before
      // the same thread is resumed with its next short-lived authorization.
      let release = server.rpc("thread/unsubscribe", json!({"threadId": id}));
      if matches!(timeout(Duration::from_secs(5), release).await, Ok(Ok(_))) {
        lease.recycle(server);
      }
    } else {
      // On a protocol error or cancellation never return this connection to
      // the pool. kill_on_drop is also the fallback for an unresponsive server.
      let _ = timeout(Duration::from_secs(3), server.interrupt()).await;
    }
    drop(lease);
    let _ = reply.send(result);
  });
  receive.await.map_err(|_| IO_ERROR)?
}

fn validate_turn(turn: &Turn) -> Result<(), String> {
  let url = url::Url::parse(&turn.mcp_url).map_err(|_| "内置工具服务地址无效")?;
  if url.scheme() != "http"
    || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
    || !url.username().is_empty()
    || url.password().is_some()
    || url.fragment().is_some()
    || turn.mcp_token.is_empty()
    || !turn.mcp_token.bytes().all(|b| b.is_ascii_graphic())
  {
    return Err("内置工具只允许经过验证的本机回环连接".into());
  }
  if !turn.cwd.is_absolute() || !turn.cwd.is_dir() {
    return Err("Codex 主脑的工作目录不存在或不是绝对路径".into());
  }
  if turn.images.iter().any(|image| !image.starts_with("data:image/") || !image.contains(";base64,")) {
    return Err("Codex 图片必须使用本地图片数据".into());
  }
  Ok(())
}

struct Server {
  command: String,
  cwd: PathBuf,
  child: Child,
  tx: ChildStdin,
  rx: Lines<BufReader<ChildStdout>>,
  seq: u64,
  starting: Option<String>,
  running: Option<Value>,
  pending: VecDeque<Value>,
}

// Disable unrelated host tools, saved memories and unsupervised subagents,
// including on resume. Explicitly select read-only again for each turn.
const CONFIG: &[&str] = &[
  r#"sandbox_mode="read-only""#,
  r#"approval_policy="on-request""#,
  // Hosted search works independently of network access for local commands.
  r#"web_search="live""#,
  "features.memories=false",
  "features.external_agent_memory_import=false",
  "features.view_image=false",
  "memories.use_memories=false",
  "memories.generate_memories=false",
  "features.multi_agent=false",
  "features.multi_agent_v2=false",
  "features.request_permissions_tool=false",
  "features.shell_tool=false",
  "features.incremental_exec_tools=false",
  "features.shell_snapshot=false",
  "features.unified_exec=false",
  "features.apply_patch_freeform=false",
  "features.js_repl=false",
  "features.code_mode=false",
  "features.apps=false",
  "features.hooks=false",
  "features.remote_plugin=false",
  "features.plugins=false",
  "features.mcp_connection_sharing=false",
  "features.in_app_local_automation=false",
  "features.recommended_plugins=false",
  "features.tool_suggest=false",
  "features.goals=false",
  "skills.include_instructions=false",
];

impl Server {
  fn spawn(turn: &Turn) -> Result<Self, String> {
    let mut command = Command::new(&turn.command);
    command
      .current_dir(&turn.cwd)
      .args(["app-server", "--listen", "stdio://"])
      .env("RUST_LOG", "off")
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .kill_on_drop(true);
    for setting in CONFIG {
      command.args(["-c", setting]);
    }
    if let Some(path) = crate::group_transport::build_augmented_path() {
      #[cfg(target_os = "macos")]
      let path = format!("{path}:/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS:/Applications/Codex.app/Contents/Resources");
      command.env("PATH", path);
    }
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = command.spawn().map_err(|e| match e.kind() {
      std::io::ErrorKind::NotFound => "未找到 Codex 可执行文件，请检查主脑命令路径".to_owned(),
      _ => format!("无法启动 Codex App Server：{e}"),
    })?;
    let tx = child.stdin.take().ok_or(IO_ERROR)?;
    let rx = BufReader::new(child.stdout.take().ok_or(IO_ERROR)?).lines();
    Ok(Self {
      child,
      tx,
      rx,
      command: turn.command.clone(),
      cwd: turn.cwd.clone(),
      seq: 0,
      starting: None,
      running: None,
      pending: VecDeque::new(),
    })
  }

  async fn send(&mut self, message: Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(&message).map_err(|_| "Codex 请求编码失败")?;
    bytes.push(b'\n');
    self.tx.write_all(&bytes).await.map_err(|_| IO_ERROR)?;
    self.tx.flush().await.map_err(|_| IO_ERROR.into())
  }

  async fn next(&mut self) -> Result<Value, String> {
    loop {
      let line = self.rx.next_line().await.map_err(|_| IO_ERROR)?.ok_or(IO_ERROR)?;
      let packet = serde_json::from_str::<Value>(&line).map_err(|_| "Codex 协议响应格式错误")?;
      if packet.get("method").is_some() && packet.get("id").is_some() {
        self.send(answer_request(&packet, self.running.as_ref())).await?;
      } else {
        return Ok(packet);
      }
    }
  }

  async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, String> {
    self.seq += 1;
    let id = self.seq;
    timeout(RPC_TIMEOUT, async {
      self.send(json!({"id":id,"method":method,"params":params})).await?;
      loop {
        let mut packet = self.next().await?;
        if packet["id"].as_u64() == Some(id) {
          if let Some(error) = packet.get("error") {
            return Err(protocol_error(method, error));
          }
          return packet.get_mut("result").map(Value::take).ok_or_else(|| IO_ERROR.into());
        }
        if method == "turn/start" && packet.get("method").is_some() {
          // Some app-server builds report deltas before the turn/start response.
          self.pending.push_back(packet);
        }
      }
    })
    .await
    .map_err(|_| format!("Codex {method} 超时"))?
  }

  async fn interrupt(&mut self) -> Result<(), String> {
    // Cancellation can race the turn/start acknowledgement. Wait briefly for
    // its ID and reject any pending approvals while winding down.
    let target = match (self.running.take(), self.starting.take()) {
      (Some(target), _) => target,
      (None, Some(thread)) => loop {
        let msg = match self.pending.pop_front() {
          Some(msg) => msg,
          None => self.next().await?,
        };
        let turn = if msg["id"].as_u64() == Some(self.seq) {
          &msg["result"]["turn"]
        } else if msg["method"] == "turn/started" && msg["params"]["threadId"] == thread {
          &msg["params"]["turn"]
        } else {
          continue;
        };
        let id = turn["id"].as_str().ok_or(IO_ERROR)?;
        break json!({"threadId":thread,"turnId":id});
      },
      _ => return Ok(()),
    };
    self.rpc("turn/interrupt", target).await.map(|_| ())
  }

  async fn execute(&mut self, turn: Turn, progress: UnboundedSender<String>) -> Reply {
    if self.seq == 0 {
      self
        .rpc(
          "initialize",
          json!({
            "clientInfo":{"name":"diehao","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}
          }),
        )
        .await
        .map_err(|_| "无法完成 Codex App Server 握手，请检查配置并升级到支持 app-server 的 Codex CLI")?;
      self.send(json!({"method":"initialized","params":{}})).await?;
    }

    let config = self.rpc("config/read", json!({"cwd": turn.cwd, "includeLayers":false})).await?;
    let servers = mcp_overrides(&config, &turn)?;
    let mut params = json!({
      "cwd":turn.cwd, "sandbox":"read-only", "approvalPolicy":"on-request",
      "config":{
        "mcp_servers": servers, "mcp_optional_startup_grace_ms":10000,
        "features.code_mode.direct_only_tool_namespaces":["mcp__diehao"]
      }
    });
    let model = turn.model.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(model) = model {
      params["model"] = json!(model);
    }
    let catalog = search_catalog(&turn, &config["config"], model).await;
    if let Some(file) = &catalog {
      params["config"]["model_catalog_json"] = json!(file.path());
    }
    let opened = if let Some(id) = turn.thread_id.as_ref() {
      params["threadId"] = json!(id);
      params["excludeTurns"] = json!(true);
      self.rpc("thread/resume", params).await?
    } else {
      params["ephemeral"] = json!(false);
      self.rpc("thread/start", params).await?
    };
    let thread =
      opened["thread"]["id"].as_str().filter(|s| !s.is_empty()).ok_or("Codex 未返回话题 ID")?.to_owned();
    if turn.thread_id.as_ref().is_some_and(|expected| *expected != thread)
      || opened["sandbox"]["type"] != "readOnly"
      || opened["sandbox"]["networkAccess"] != false
    {
      return Err("Codex 返回了错误的话题或未启用只读沙箱，已停止".into());
    }
    let status = self.rpc("mcpServerStatus/list", json!({"threadId":thread})).await?;
    check_mcp(&status, &turn.mcp_url)?;
    let mut input = vec![json!({"type":"text","text":turn.prompt,"text_elements":[]})];
    input.extend(turn.images.into_iter().map(|url| json!({"type":"image","url":url})));
    self.starting = Some(thread.clone());
    let started = self
      .rpc(
        "turn/start",
        json!({
          "threadId":thread, "input":input, "approvalPolicy":"on-request",
          "sandboxPolicy":{"type":"readOnly","networkAccess":false}
        }),
      )
      .await;
    self.starting = None;
    let started = started?;
    let turn_id = started["turn"]["id"].as_str().ok_or("Codex 未返回轮次 ID")?;
    self.running = Some(json!({"threadId":thread,"turnId":turn_id}));
    let mut text = ReplyText::default();
    loop {
      let packet = match self.pending.pop_front() {
        Some(packet) => packet,
        None => timeout(SILENCE_TIMEOUT, self.next()).await.map_err(|_| "Codex 回复超时")??,
      };
      let p = &packet["params"];
      if p["threadId"] != thread {
        continue;
      }
      let method = packet["method"].as_str().unwrap_or_default();
      if method == "turn/completed" && p["turn"]["id"] == turn_id {
        self.running = None;
        self.pending.clear();
        let final_text = text.finish(&p["turn"])?;
        return Ok((thread, final_text));
      }
      if p["turnId"] != turn_id {
        continue;
      }
      if method == "error" && p["willRetry"] == false {
        return Err(protocol_error("turn", &p["error"]));
      }
      if let Some(partial) = text.update(method, p) {
        let _ = progress.send(partial.to_owned());
      }
    }
  }
}

// Codex 0.180 omits hosted web_search on the Responses Lite wire format,
// even in live mode. Keep the selected model and its other capabilities.
// Only the models array goes into the private, turn-scoped catalog.
fn full_search_catalog(mut source: Value, selected: Option<&str>) -> Option<NamedTempFile> {
  let mut models = source.get_mut("models")?.take();
  let mut changed = false;
  for model in models.as_array_mut()? {
    if selected.is_some_and(|id| model["slug"] != id)
      || model["use_responses_lite"] != true
      || model["supports_search_tool"] == false
    {
      continue;
    }
    model["use_responses_lite"] = json!(false);
    changed = true;
  }
  if !changed {
    return None;
  }
  let mut file = NamedTempFile::new().ok()?;
  let data = serde_json::to_vec(&json!({"models":models})).ok()?;
  std::io::Write::write_all(&mut file, &data).ok()?;
  Some(file)
}

async fn search_catalog(turn: &Turn, config: &Value, model: Option<&str>) -> Option<NamedTempFile> {
  let selected = model.or_else(|| config["model"].as_str());
  if let Some(path) = config["model_catalog_json"].as_str() {
    let source = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    return full_search_catalog(source, selected);
  }
  let home = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
      .map(|p| PathBuf::from(p).join(".codex"))
  })?;
  if let Some(source) = std::fs::read(home.join("models_cache.json"))
    .ok()
    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    .filter(|v| v["models"].is_array())
  {
    return full_search_catalog(source, selected);
  }
  // On first launch there may not be a cache yet. --bundled never refreshes
  // the catalog online. Older CLIs can continue without this compatibility fix.
  let mut command = Command::new(&turn.command);
  command.args(["debug", "models", "--bundled"]).current_dir(&turn.cwd).kill_on_drop(true);
  #[cfg(windows)]
  command.creation_flags(0x08000000);
  let result = timeout(Duration::from_secs(5), command.output()).await.ok()?.ok()?;
  if !result.status.success() {
    return None;
  }
  full_search_catalog(serde_json::from_slice(&result.stdout).ok()?, selected)
}

// App-server merges dotted configuration. Replacing it with {} alone leaves
// the user's MCP tools enabled. Disable each one just for this conversation.
fn mcp_overrides(config: &Value, turn: &Turn) -> Result<Value, String> {
  let config = config["config"].as_object().ok_or("无法核对 Codex 工具配置")?;
  let mut servers = json!({});
  if let Some(existing) = config.get("mcp_servers").filter(|v| !v.is_null()) {
    for name in existing.as_object().ok_or("Codex MCP 配置类型不正确")?.keys() {
      if name == "diehao" {
        return Err("Codex 配置已有同名 diehao MCP 服务，无法安全附加主脑工具".into());
      }
      servers[name] = json!({"enabled":false});
    }
  }
  servers["diehao"] = json!({
    "enabled":true,
    "url":turn.mcp_url,
    "http_headers":{"Authorization":format!("Bearer {}",turn.mcp_token)},
    "startup_timeout_sec":20, "tool_timeout_sec":660,
  });
  Ok(servers)
}

fn check_mcp(status: &Value, expected_url: &str) -> Result<(), String> {
  let items = status["data"].as_array().ok_or("Codex 未返回本机工具状态")?;
  let mut enabled = items.iter().filter(|s| s["runtimeStatus"] != "disabled");
  let svc = enabled.next().ok_or("Codex 未加载叠号工具")?;
  if enabled.next().is_some()
    || !status["nextCursor"].is_null()
    || svc["name"] != "diehao"
    || svc["httpUrl"] != expected_url
    || svc["runtimeStatus"] != "connected"
    || !svc["pluginId"].is_null()
  {
    return Err("Codex 未能独立连接本轮叠号工具，已停止。请检查 CLI 版本与本机服务".into());
  }
  Ok(())
}

// Never include raw protocol error data in UI/log output. It may contain
// request headers, a tool result or other private session information.
fn protocol_error(method: &str, error: &Value) -> String {
  let note = error["message"].as_str().unwrap_or_default().to_ascii_lowercase();
  let reason = if error["code"] == -32601 || note.contains("method not found") {
    "本机 Codex 版本不支持此协议，请升级 Codex CLI"
  } else if ["unauthorized", "unauthenticated", "login", "sign in", "authentication", "401"]
    .iter()
    .any(|s| note.contains(s))
  {
    "请检查本机 Codex 登录状态"
  } else if note.contains("limit") || note.contains("quota") {
    "配额或请求频率受限"
  } else if method == "thread/resume" {
    "原话题暂时无法恢复，请重试或新建对话"
  } else if note.contains("model") {
    "模型不可用，请检查模型设置"
  } else {
    "请检查本机 Codex 版本与连接状态"
  };
  format!("Codex {method} 失败：{reason}")
}

fn answer_request(request: &Value, active: Option<&Value>) -> Value {
  let id = &request["id"];
  let p = &request["params"];
  let result = match request["method"].as_str().unwrap_or_default() {
    "mcpServer/elicitation/request" => {
      // Let only the verified, per-turn loopback broker decide approvals.
      // Never confirm forms, credential requests, or persistent permissions.
      let verified = active
        .is_some_and(|turn| p["threadId"] == turn["threadId"] && p["turnId"] == turn["turnId"])
        && p["serverName"] == "diehao"
        && matches!(p["mode"].as_str(), Some("form" | "openai/form"))
        && p["_meta"]["codex_approval_kind"] == "mcp_tool_call"
        && p["requestedSchema"]["properties"].as_object().is_some_and(|obj| obj.is_empty());
      if verified {
        json!({"action":"accept","content":{},"_meta":null})
      } else {
        json!({"action":"decline","content":null,"_meta":null})
      }
    }
    "item/permissions/requestApproval" => json!({"permissions":{},"scope":"turn"}),
    "execCommandApproval" | "applyPatchApproval" => json!({"decision":"denied"}),
    "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
      json!({"decision":"decline"})
    }
    "item/tool/requestUserInput" => json!({"answers":{}}),
    "currentTime/read" => {
      json!({"currentTimeAt":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()})
    }
    _ => return json!({"id":id,"error":{"code":-32601,"message":"Unsupported server request"}}),
  };
  json!({"id":id,"result":result})
}

#[derive(Default)]
struct ReplyText {
  item_id: String,
  text: String,
}

impl ReplyText {
  fn update(&mut self, method: &str, p: &Value) -> Option<&str> {
    match method {
      "item/agentMessage/delta" => {
        let item = p["itemId"].as_str()?;
        if self.item_id != item {
          self.item_id = item.to_owned();
          self.text.clear();
        }
        self.text.push_str(p["delta"].as_str()?);
      }
      "item/completed" if p["item"]["type"] == "agentMessage" => {
        let full = p["item"]["text"].as_str()?;
        if full.is_empty() || self.text == full {
          return None;
        }
        self.text = full.to_owned();
      }
      _ => return None,
    }
    Some(&self.text)
  }

  fn finish(self, turn: &Value) -> Result<String, String> {
    match turn["status"].as_str() {
      Some("completed") => {
        let body = turn["items"]
          .as_array()
          .and_then(|items| {
            items
              .iter()
              .rev()
              .filter(|i| i["type"] == "agentMessage")
              .find_map(|i| i["text"].as_str().filter(|s| !s.trim().is_empty()))
          })
          .unwrap_or(&self.text);
        if body.trim().is_empty() {
          return Err("Codex 未返回文本回复".into());
        }
        Ok(body.to_owned())
      }
      Some("interrupted" | "cancelled") => Err("已停止 Codex 回复".into()),
      _ => Err(protocol_error("turn", &turn["error"])),
    }
  }
}

#[cfg(test)]
mod tests;
