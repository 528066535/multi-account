// Local-only Codex orchestration. Nothing in this module changes the public MCP server,
// account credentials, synchronized agent definitions, or the user's Codex configuration.
use super::*;
use crate::protocol_client::DirectUploadAttachment;
use crate::{brain_memory as memory, codex_server};
use serde_json::{json, Value};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, watch};

mod tools;
#[cfg(target_os = "macos")]
pub(super) use tools::muse_window;

static BUSY: OnceLock<StdMutex<HashSet<String>>> = OnceLock::new();
static STOP: OnceLock<watch::Sender<u64>> = OnceLock::new();

fn busy() -> std::sync::MutexGuard<'static, HashSet<String>> {
  BUSY
    .get_or_init(Default::default)
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

fn stop_signal() -> &'static watch::Sender<u64> {
  STOP.get_or_init(|| watch::channel(0).0)
}

static PAUSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn stop_all() {
  PAUSED.store(true, Ordering::SeqCst);
  stop_signal().send_modify(|v| *v = v.wrapping_add(1));
  #[cfg(target_os = "macos")]
  crate::cua_driver::shutdown();
  codex_server::shutdown();
}

struct Running(String);

impl Running {
  fn start(scope: String) -> Result<Self, String> {
    if !busy().insert(scope.clone()) {
      return Err("该主脑话题正在处理上一条消息".into());
    }
    Ok(Self(scope))
  }
}

impl Drop for Running {
  fn drop(&mut self) {
    busy().remove(&self.0);
  }
}

// Only migrate a local Codex exec preset, never an arbitrary CLI wrapper, a
// script running Codex as a subprocess, or a command that contains custom flags.
pub(super) fn is_codex(agent: &ExternalAgentRecord) -> bool {
  if agent.kind != ExternalAgentKind::LocalCli || !is_codex_executable(&agent.command) {
    return false;
  }
  let mut args = agent.args.iter().map(String::as_str);
  match args.next() {
    Some("exec") | Some("app-server") => (),
    _ => return false,
  }
  while let Some(arg) = args.next() {
    match arg {
      "-"
      | "{prompt}"
      | "--skip-git-repo-check"
      | "--ephemeral"
      | "--no-read-memories"
      | "--no-subagents"
      | "--ignore-user-config" => (),
      "--sandbox" | "-s" if args.next() == Some("read-only") => (),
      "--color" if args.next() == Some("never") => (),
      "--model" | "-m" if args.next().is_some() => (),
      _ => return false,
    }
  }
  true
}

fn is_codex_executable(command: &str) -> bool {
  matches!(
    Path::new(command).file_name().and_then(|s| s.to_str()),
    Some("codex" | "codex.exe")
  )
}

fn codex_location(command: &str) -> Option<PathBuf> {
  let path = Path::new(command);
  if path.is_absolute() {
    return path.is_file().then(|| path.to_owned());
  }
  if path.components().count() != 1 {
    return None;
  }
  let paths = group_transport::build_augmented_path()
    .or_else(|| std::env::var("PATH").ok())
    .unwrap_or_default();
  for dir in std::env::split_paths(&paths).filter(|p| p.is_absolute()) {
    let candidate = dir.join(command);
    if candidate.is_file() {
      return Some(candidate);
    }
    #[cfg(windows)]
    if candidate.with_extension("exe").is_file() {
      return Some(candidate.with_extension("exe"));
    }
  }
  #[cfg(target_os = "macos")]
  for candidate in [
    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
    "/Applications/Codex.app/Contents/Resources/codex",
  ] {
    if Path::new(candidate).is_file() {
      return Some(PathBuf::from(candidate));
    }
  }
  None
}

fn legacy_flag(dir: &Path, agent_id: &str) -> PathBuf {
  dir.join(format!(
    "legacy-codex-{}.flag",
    Uuid::parse_str(agent_id).unwrap_or_default().simple()
  ))
}

pub(super) fn enabled(dir: &Path, agent: &ExternalAgentRecord) -> bool {
  is_codex(agent) && Uuid::parse_str(&agent.id).is_ok() && !legacy_flag(dir, &agent.id).exists()
}

#[cfg(target_os = "macos")]
fn driver_path(app: &AppHandle) -> PathBuf {
  app
    .path()
    .resource_dir()
    .unwrap_or_default()
    .join("cua-driver/cua-driver")
}

pub(super) fn direct_scope(agent: &str, key: &AccountKey, topic: Option<&str>) -> String {
  let topic = topic.filter(|s| !s.is_empty()).unwrap_or("initial");
  format!(
    "direct:cli:{agent}:{}:{}:{topic}",
    key.provider_id.as_str(),
    key.uuid
  )
}

fn selected_scope(
  store: &AccountsStoreFile,
  agent: &ExternalAgentRecord,
  channel: &AccountKey,
  group: Option<&str>,
) -> Result<String, String> {
  if let Some(gid) = group {
    if !store
      .group_chats
      .iter()
      .any(|g| g.id == gid && g.members.contains(&agent.account_key()))
    {
      return Err("该成员不属于当前群聊".into());
    }
    return Ok(format!("group:{gid}:{}", agent.id));
  }
  if *channel != agent.account_key() && !crate::storage::is_local_brain_channel_key(channel) {
    return Err("主脑会话和当前账号不匹配".into());
  }
  let topic = store
    .cue_direct_chats
    .iter()
    .find(|c| c.provider_id.as_ref() == Some(&channel.provider_id) && c.account_uuid == channel.uuid)
    .and_then(|chat| chat.active_topic_id.as_deref());
  Ok(direct_scope(&agent.id, channel, topic))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
  action: String,
  agent_id: String,
  channel_provider: Option<String>,
  channel_id: Option<String>,
  group_id: Option<String>,
  scope: Option<String>,
  memory_id: Option<String>,
  text: Option<String>,
  enabled: Option<bool>,
}

impl SessionManager {
  pub(crate) async fn brain_control(&self, app: &AppHandle, request: Value) -> Result<Value, String> {
    if request["action"] == "decide" {
      return tools::decide(&request);
    }
    let rq: Request = serde_json::from_value(request).map_err(|_| "主脑参数无效")?;
    let locked = self.inner.lock().await;
    let agent = locked
      .store
      .external_agents
      .iter()
      .find(|a| {
        a.id == rq.agent_id
          && is_codex(a)
          && Self::is_local_usable_external_agent(&locked.store, a)
          && Uuid::parse_str(&a.id).is_ok()
      })
      .ok_or("找不到本机 Codex 主脑")?
      .clone();
    let dir = locked.app_data_dir.clone();
    let key = AccountKey {
      provider_id: ProviderId::parse(rq.channel_provider.as_deref().unwrap_or("cli")).ok_or("无效渠道")?,
      uuid: rq.channel_id.unwrap_or_else(|| agent.id.clone()),
    };
    let scope = selected_scope(&locked.store, &agent, &key, rq.group_id.as_deref())?;
    let desktop_enabled = locked.store.settings.computer_use.enabled;
    drop(locked);
    let agent_scope = format!("direct:cli:{}", agent.id);
    let target = rq.scope.as_deref().unwrap_or(&scope);
    if target != scope && (rq.group_id.is_some() || (target != agent_scope && target != "global")) {
      return Err("记忆范围不属于当前对话".into());
    }

    let running = {
      let active = busy();
      let running = active
        .iter()
        .any(|v| v.starts_with(&format!("{agent_scope}:")) || v.ends_with(&format!(":{}", agent.id)));
      if rq.action != "status" && (running || (target == "global" && !active.is_empty())) {
        return Err("请等待主脑完成本轮或先停止回复".into());
      }
      match rq.action.as_str() {
        "status" => (),
        "resume" => {
          PAUSED.store(false, Ordering::SeqCst);
          crate::desktop_tools::reset_emergency_stop();
        }
        "save" => {
          memory::save(
            &dir,
            target,
            rq.memory_id.as_deref(),
            rq.text.as_deref().unwrap_or(""),
          )?;
        }
        "delete" => memory::delete(&dir, target, rq.memory_id.as_deref().ok_or("请指定记忆")?)?,
        "reset" => memory::forget_thread(&dir, &scope)?,
        "engine" => {
          let path = legacy_flag(&dir, &agent.id);
          let on = rq.enabled.ok_or("请选择引擎")?;
          if on && path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
          } else if !on {
            std::fs::write(&path, b"classic").map_err(|e| e.to_string())?;
          }
        }
        _ => return Err("不支持的主脑操作".into()),
      }
      running
    };
    #[cfg(target_os = "macos")]
    let driver_ready = {
      static READY: OnceLock<bool> = OnceLock::new();
      let binary = driver_path(app);
      tokio::task::spawn_blocking(move || *READY.get_or_init(|| crate::cua_driver::verified(&binary)))
        .await
        .unwrap_or(false)
    };
    #[cfg(not(target_os = "macos"))]
    let driver_ready = {
      let _ = app;
      false
    };
    let perms = crate::desktop_tools::check_permissions();
    Ok(json!({
      "enabled":enabled(&dir,&agent), "paused": PAUSED.load(Ordering::SeqCst), "currentScope":scope, "agentScope":agent_scope,
      "memories":memory::list(&dir,&scope)?, "hasThread": memory::thread_id(&dir,&scope)?.is_some(),
      "running":running, "desktopEnabled":desktop_enabled, "driverReady":driver_ready,
      "accessibility":perms.accessibility,"screenRecording":perms.screen_recording,
      "codexAvailable":codex_location(&agent.command).is_some()
    }))
  }

  #[allow(clippy::too_many_arguments)]
  pub(super) async fn codex_turn(
    self: &Arc<Self>,
    app: &AppHandle,
    agent: &ExternalAgentRecord,
    key: &AccountKey,
    msg_id: &str,
    group: Option<&str>,
    prompt: &str,
    uploads: &[DirectUploadAttachment],
    progress: UnboundedSender<String>,
  ) -> Result<String, String> {
    let mut stopped = stop_signal().subscribe();
    let (dir, scope, desktop, seed) = {
      let locked = self.inner.lock().await;
      if !Self::is_local_usable_external_agent(&locked.store, agent) {
        return Err("该主脑属于另一台设备".into());
      }
      let scope = selected_scope(&locked.store, agent, key, group)?;
      let mut seed = None;
      if group.is_none() {
        let chat = locked
          .store
          .cue_direct_chats
          .iter()
          .find(|c| c.provider_id.as_ref() == Some(&key.provider_id) && c.account_uuid == key.uuid)
          .ok_or("该对话已被删除")?;
        let idx = chat
          .messages
          .iter()
          .position(|m| m.id == msg_id)
          .ok_or("话题已切换，请在原话题继续")?;
        if idx > 0 {
          let question = &chat.messages[idx - 1].content;
          seed = Self::build_muse_direct_prompt(&chat.messages[..idx - 1], question)
            .map(|history| (history, question.clone()));
        }
      }
      (
        locked.app_data_dir.clone(),
        scope,
        locked.store.settings.computer_use.enabled,
        seed,
      )
    };
    let _busy = Running::start(scope.clone())?;
    if !PAUSED.load(Ordering::SeqCst) {
      crate::desktop_tools::reset_emergency_stop();
    }
    let thread_id = memory::thread_id(&dir, &scope)?;
    let context = memory::context(&dir, &scope, prompt)?;
    // An existing thread already contains previous messages. Preserve the app's
    // note/template prefixes, and only seed the six-message history on migration.
    let mut prompt = prompt.to_owned();
    if thread_id.is_some() {
      if let Some((history, question)) = seed {
        prompt = prompt.replacen(&history, &question, 1);
      }
    }
    let cwd = match agent.workdir.as_deref().filter(|s| !s.is_empty()) {
      Some(path) => PathBuf::from(path),
      None => {
        let root = dir
          .join("codex-workspaces")
          .join(normalize_uuid(&agent.id).ok_or("无效主脑账号")?);
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        root
      }
    };
    let command = codex_location(&agent.command).ok_or("未找到本机 Codex，请检查主脑的命令路径")?;
    let model = agent
      .args
      .windows(2)
      .find(|a| matches!(a[0].as_str(), "-m" | "--model"))
      .map(|a| a[1].clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
      .await
      .map_err(|e| format!("无法启动本轮私有 MCP：{e}"))?;
    let token = crate::browser_bridge::generate_bridge_token();
    let mcp_url = format!("http://{}/mcp", listener.local_addr().map_err(|e| e.to_string())?);
    let mut host = tools::Host::new(app, self, &agent.name, &dir, &scope, desktop);
    let images = uploads
      .iter()
      .filter(|a| {
        matches!(
          a.mime_type.as_str(),
          "image/jpeg" | "image/png" | "image/webp" | "image/gif"
        ) && !a.data_base64.is_empty()
      })
      .map(|a| format!("data:{};base64,{}", a.mime_type, a.data_base64))
      .collect();
    let turn = codex_server::Turn {
      command: command.to_string_lossy().into_owned(),
      cwd,
      thread_id,
      model,
      images,
      mcp_url,
      mcp_token: token.clone(),
      prompt: format!("{}\n{context}\n{prompt}", host.instructions()),
    };
    // The per-turn server, credentials, approvals and CUA lease live exactly as
    // long as this future. Dropping it also interrupts the app-server turn.
    let (id, answer) = tokio::select! {
      biased;
      _ = stopped.changed() => return Err("主脑任务已停止".into()),
      result = codex_server::run_turn(turn,progress) => result?,
      result = host.serve(listener,&token) => return Err(result),
    };
    let locked = self.inner.lock().await;
    let still_valid = if let Some(gid) = group {
      locked
        .store
        .group_chats
        .iter()
        .any(|g| g.id == gid && g.messages.iter().any(|m| m.id == msg_id))
    } else {
      locked.store.cue_direct_chats.iter().any(|c| {
        c.account_uuid == key.uuid
          && c.provider_id.as_ref() == Some(&key.provider_id)
          && (c.messages.iter().any(|m| m.id == msg_id)
            || c
              .archived_topics
              .iter()
              .any(|t| t.messages.iter().any(|m| m.id == msg_id)))
      })
    };
    if still_valid {
      memory::save_thread(&dir, &scope, &id)?;
    }
    Ok(answer)
  }
}

#[cfg(test)]
mod tests;
