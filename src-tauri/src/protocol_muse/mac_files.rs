//! Mac node for Muse. Computer control turns the node on; files and shell run locally.
mod reconnect;
mod scope;
pub(crate) use scope::local;
mod wire;
mod workspaces;
use crate::session_manager::SessionManager;
use crate::storage::{AccountKey, AccountRecord};
use reconnect::Grant;
use scope::Folder;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
  uuid: String,
  folder: String,
  wide: bool,
  phase: &'static str,
  detail: String,
  requests: u32,
  remembered: bool,
}

struct Session {
  app: AppHandle,
  key: AccountKey,
  dir: PathBuf,
  node: uuid::Uuid,
  seen: Mutex<VecDeque<String>>,
  account: String,
  identity: Option<String>,
  folder: Arc<Folder>,
  wide: bool,
}

struct Live {
  session: Arc<Session>,
  status: Status,
  // Removing or replacing the entry immediately cancels its network task.
  _stop: oneshot::Sender<()>,
}

fn sessions() -> std::sync::MutexGuard<'static, HashMap<String, Live>> {
  static SESSIONS: OnceLock<Mutex<HashMap<String, Live>>> = OnceLock::new();
  SESSIONS
    .get_or_init(Default::default)
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

fn notify(app: &AppHandle) {
  let _ = app.emit_to("manager", "muse-folder-changed", ());
}
pub(crate) fn active(uuid: &str) -> bool {
  sessions().contains_key(uuid)
}
// Serialize revocation with startup insertion so an in-flight restore cannot
// recreate a session after the user has disconnected it.
pub(crate) fn disconnect(dir: &Path, uuid: &str) -> Result<(), String> {
  let (removed, result) = {
    let mut list = sessions();
    (list.remove(uuid), reconnect::update(dir, uuid, None))
  };
  if let Some(old) = removed {
    notify(&old.session.app);
  }
  result
}

pub(crate) fn stop_all() {
  let mut list = sessions();
  let old = std::mem::take(&mut *list);
  if let Some(entry) = old.values().next() {
    drop(list);
    notify(&entry.session.app);
  }
}

fn drop_live(uuid: &str) {
  let removed = sessions().remove(uuid);
  if let Some(old) = removed {
    notify(&old.session.app);
  }
}

impl Session {
  fn remember_request(&self, request: &str) -> bool {
    let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
    if seen.iter().any(|v| v == request) {
      return false;
    }
    if seen.len() >= 256 {
      seen.pop_front();
    }
    seen.push_back(request.to_owned());
    true
  }

  fn current(&self) -> bool {
    sessions()
      .get(&self.key.uuid)
      .is_some_and(|v| std::ptr::eq(Arc::as_ptr(&v.session), self))
  }
  fn change(&self, phase: &'static str, detail: &str, used: bool) {
    {
      let mut list = sessions();
      let Some(item) = list.get_mut(&self.key.uuid) else {
        return;
      };
      if !std::ptr::eq(Arc::as_ptr(&item.session), self) {
        return;
      }
      item.status.phase = phase;
      item.status.detail = detail.to_string();
      if used {
        item.status.requests = item.status.requests.saturating_add(1);
      }
    }
    notify(&self.app);
  }
  fn revoke(&self) {
    let mut list = sessions();
    if list
      .get(&self.key.uuid)
      .is_some_and(|v| std::ptr::eq(Arc::as_ptr(&v.session), self))
    {
      list.remove(&self.key.uuid);
      let _ = reconnect::update(&self.dir, &self.key.uuid, None);
      drop(list);
      notify(&self.app);
    }
  }
  async fn valid(&self, mgr: &SessionManager) -> bool {
    self.current()
      && mgr
        .muse_file_account(&self.key)
        .await
        .is_ok_and(|acc| acc.account_email == self.identity && acc.alias == self.account)
  }
  async fn execute(self: &Arc<Self>, mgr: &SessionManager, op: &str, args: &Value) -> Result<Value, String> {
    if crate::desktop_tools::is_emergency_stopped() {
      return Err("电脑控制已急停".into());
    }
    if !mgr.get_computer_use_settings().await.enabled {
      return Err("电脑控制未启用".into());
    }
    if !self.valid(mgr).await {
      return Err("本机文件节点已停止".into());
    }
    if matches!(op, "system.run" | "system.run_shell") {
      return self.run_shell(mgr, args).await;
    }
    let raw = match args.get("path") {
      Some(Value::String(s)) => s.as_str(),
      None if matches!(op, "files.list" | "files.search") => ".",
      _ => return Err("请提供文件路径".into()),
    };
    let resolved = local::resolve_path(&self.dir, &self.key.uuid, raw)?;
    let session = self.clone();
    let requested = raw.to_owned();
    let args = args.clone();
    let op = op.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
      if !session.current() || crate::desktop_tools::is_emergency_stopped() {
        return Err("本机文件节点已停止".into());
      }
      match op.as_str() {
        "files.list" | "files.search" => {
          let folder = Folder::open(&resolved)?;
          let mut result = folder.list(Path::new(""), &args, op == "files.search")?;
          result["path"] = json!(requested);
          Ok(result)
        }
        "files.read" => {
          let file_name = resolved
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("需要指明文件名")?;
          let parent = resolved.parent().ok_or("需要指明文件名")?;
          let mut result = Folder::open(parent)?.read(Path::new(file_name), &args)?;
          result["path"] = json!(requested);
          Ok(result)
        }
        "files.edit" | "files.write" => {
          let mut local_args = args.clone();
          local_args["path"] = json!(resolved);
          local_args["action"] = json!(if op == "files.edit" { "edit" } else { "write" });
          if op == "files.write" && local_args.get("content").and_then(Value::as_str).is_none() {
            if let Some(text) = local_args.get("text").and_then(Value::as_str) {
              local_args["content"] = json!(text);
            }
          }
          if op == "files.edit" {
            if local_args.get("old_text").and_then(Value::as_str).is_none() {
              if let Some(text) = local_args.get("old").and_then(Value::as_str) {
                local_args["old_text"] = json!(text);
              }
            }
            if local_args.get("new_text").and_then(Value::as_str).is_none() {
              if let Some(text) = local_args.get("new").and_then(Value::as_str) {
                local_args["new_text"] = json!(text);
              }
            }
          }
          let content = if op == "files.edit" {
            local_args["new_text"].as_str().unwrap_or("")
          } else {
            local_args["content"].as_str().ok_or("files.write 需要 content 文本")?
          };
          if content.len() > 8 * 1024 * 1024 {
            return Err("单次写入不能超过 8 MB".into());
          }
          let message = local::execute(&local_args)?;
          Ok(json!({"ok":true,"path":requested,"message":message}))
        }
        _ => Err("此节点只支持列目录、搜索、读取、编辑、写入文本和执行命令".into()),
      }
    })
    .await
    .map_err(|_| "本机文件操作失败".to_string())?
  }

  async fn run_shell(self: &Arc<Self>, mgr: &SessionManager, args: &Value) -> Result<Value, String> {
    let command = shell_command(args)?;
    if command.len() > 32 * 1024 {
      return Err("命令过长".into());
    }
    if catastrophic_shell(&command) {
      return Err("已阻止高风险命令".into());
    }
    let cwd_raw = args
      .get("cwd")
      .or_else(|| args.get("workdir"))
      .and_then(Value::as_str)
      .unwrap_or(".");
    let cwd = shell_workdir(&self.dir, &self.key.uuid, cwd_raw)?;
    let timeout_secs = args
      .get("timeout_secs")
      .and_then(Value::as_u64)
      .or_else(|| args.get("timeout_ms").and_then(Value::as_u64).map(|ms| ms.div_ceil(1000)))
      .unwrap_or(120)
      .clamp(1, 600);
    let settings = mgr.get_computer_use_settings().await;
    let output = crate::desktop_tools::execute_desktop_tool_with_caller(
      "desktop_shell",
      &json!({
        "command": command,
        "workdir": cwd.to_string_lossy(),
        "timeout_secs": timeout_secs
      }),
      &settings,
      Some("Muse"),
    )
    .await?;
    if !self.current() || crate::desktop_tools::is_emergency_stopped() {
      return Err("本机文件节点已停止".into());
    }
    Ok(shell_payload(&output.text))
  }
}

fn shell_command(args: &Value) -> Result<String, String> {
  if let Some(command) = args
    .get("command")
    .or_else(|| args.get("cmd"))
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|s| !s.is_empty())
  {
    return Ok(command.to_owned());
  }
  let program = args
    .get("program")
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .ok_or("请提供要执行的命令")?;
  let mut parts = vec![shell_quote(program)];
  if let Some(items) = args.get("args").and_then(Value::as_array) {
    for item in items {
      let Some(arg) = item.as_str() else {
        return Err("命令参数必须是文本".into());
      };
      parts.push(shell_quote(arg));
    }
  }
  Ok(parts.join(" "))
}

fn shell_quote(value: &str) -> String {
  format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn shell_workdir_for_account(dir: &Path, uuid: &str, raw: &str) -> Result<PathBuf, String> {
  shell_workdir(dir, uuid, raw)
}

fn shell_workdir(dir: &Path, uuid: &str, raw: &str) -> Result<PathBuf, String> {
  let raw = raw.trim();
  if raw.is_empty() || raw.contains('\0') {
    return Err("工作目录不能为空".into());
  }
  let home = || {
    std::env::var_os("HOME")
      .map(PathBuf::from)
      .ok_or_else(|| "无法确定个人主目录".to_string())
  };
  let path = if Path::new(raw).is_absolute() {
    PathBuf::from(raw)
  } else if raw == "~" {
    home()?
  } else if let Some(tail) = raw.strip_prefix("~/") {
    home()?.join(tail)
  } else {
    let base = match workspaces::load(dir)?.remove(uuid) {
      Some(path) => path,
      None => home()?,
    };
    base.join(raw)
  };
  if !path.is_dir() {
    return Err("工作目录不存在".into());
  }
  Ok(path)
}

fn catastrophic_shell(command: &str) -> bool {
  let normalized = command
    .to_ascii_lowercase()
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ");
  normalized.contains("rm -rf /")
    || normalized.contains("rm -fr /")
    || normalized.contains("mkfs.")
    || normalized.contains("diskutil erasedisk")
    || normalized.contains("format-volume")
    || normalized.contains("shutdown ")
    || normalized == "shutdown"
    || normalized == "reboot"
    || normalized.starts_with("reboot ")
    || normalized.contains(":(){ :|:& };:")
}

fn shell_payload(text: &str) -> Value {
  let mut exit_code = -1;
  let mut stdout = String::new();
  let mut stderr = String::new();
  let mut section = "";
  for (i, line) in text.lines().enumerate() {
    if i == 0 {
      if let Some(code) = line.strip_prefix("exit_code=") {
        exit_code = code.parse().unwrap_or(-1);
        continue;
      }
    }
    if line == "STDOUT:" {
      section = "stdout";
      continue;
    }
    if line == "STDERR:" {
      section = "stderr";
      continue;
    }
    let target = if section == "stderr" { &mut stderr } else { &mut stdout };
    if !target.is_empty() {
      target.push('\n');
    }
    target.push_str(line);
  }
  json!({
    "ok": exit_code == 0,
    "exit_code": exit_code,
    "stdout": stdout,
    "stderr": stderr,
    "timed_out": false,
    "output": text
  })
}

async fn choose(app: &AppHandle, mgr: &Arc<SessionManager>, key: &AccountKey) -> Result<(), String> {
  let account = mgr.muse_workspace_account(key).await?;
  let alias = account.alias;
  let window = app.get_window("main").ok_or("找不到叠号窗口")?;
  let dir = mgr.app_data_dir().await;
  let mut picker = app.dialog().file().set_parent(&window);
  if let Some(current) = workspaces::load(&dir)?.get(&key.uuid) {
    picker = picker.set_directory(current);
  }
  let (tx, rx) = oneshot::channel();
  picker
    .set_title(format!("选择 Muse「{alias}」优先读写的文件夹"))
    .pick_folder(move |p| {
      let _ = tx.send(p);
    });
  let Some(selected) = rx.await.map_err(|_| "无法打开文件夹选择器")? else {
    return Ok(());
  };
  let path = selected.into_path().map_err(|_| "仅支持本机文件夹")?;
  let folder = Folder::open(&path)?;
  let current = mgr.muse_workspace_account(key).await?;
  if current.account_email != account.account_email || current.alias != alias {
    return Err("账号已变化，请重新选择".into());
  }
  if workspaces::load(&dir)?.get(&key.uuid) == Some(&folder.path) {
    return ensure_account(app, mgr, key).await;
  }
  drop_live(&key.uuid);
  workspaces::update(&dir, &key.uuid, Some(&folder.path))?;
  notify(app);
  ensure_account(app, mgr, key).await
}

fn workspace_path(app: &AppHandle, dir: &Path, uuid: &str) -> Result<PathBuf, String> {
  match workspaces::load(dir)?.remove(uuid) {
    Some(path) => Ok(path),
    None => app.path().home_dir().map_err(|_| "无法确定个人主目录".into()),
  }
}

fn paused(dir: &Path, uuid: &str) -> bool {
  reconnect::load(dir)
    .ok()
    .and_then(|grants| grants.get(uuid).map(|grant| grant.paused))
    .unwrap_or(false)
}

async fn set_paused(dir: &Path, uuid: &str, paused: bool) -> Result<(), String> {
  let mut grants = reconnect::load(dir)?;
  if let Some(grant) = grants.get_mut(uuid) {
    grant.paused = paused;
    reconnect::update(dir, uuid, Some(grant))?;
  }
  Ok(())
}

async fn pause_account(
  app: &AppHandle,
  mgr: &Arc<SessionManager>,
  uuid: &str,
) -> Result<(), String> {
  let dir = mgr.app_data_dir().await;
  let key = AccountKey {
    provider_id: crate::providers::ProviderId::muse(),
    uuid: uuid.into(),
  };
  if reconnect::load(&dir)?.contains_key(uuid) {
    set_paused(&dir, uuid, true).await?;
  } else if mgr.get_computer_use_settings().await.enabled {
    if let Ok(account) = mgr.muse_file_account(&key).await {
      let path = workspace_path(app, &dir, uuid)?;
      if let Ok(folder) = Folder::open(&path) {
        let mut grant = Grant::new(&account, &folder, true, true)?;
        grant.paused = true;
        reconnect::update(&dir, uuid, Some(&grant))?;
      }
    }
  }
  drop_live(uuid);
  notify(app);
  Ok(())
}

fn start(
  app: &AppHandle,
  mgr: Arc<SessionManager>,
  dir: PathBuf,
  account: AccountRecord,
  folder: Folder,
  grant: Grant,
) -> Result<(), String> {
  let key = AccountKey {
    provider_id: crate::providers::ProviderId::muse(),
    uuid: account.uuid,
  };
  let session = Arc::new(Session {
    app: app.clone(),
    key: key.clone(),
    dir: dir.clone(),
    node: grant.node,
    seen: Mutex::new(VecDeque::new()),
    account: account.alias,
    identity: account.account_email,
    folder: Arc::new(folder),
    wide: true,
  });
  let (tx, rx) = oneshot::channel();
  let status = Status {
    uuid: key.uuid.clone(),
    folder: session.folder.name.clone(),
    wide: true,
    remembered: true,
    phase: "connecting",
    detail: "正在连接 Muse".into(),
    requests: 0,
  };
  {
    let mut live = sessions();
    if live.contains_key(&key.uuid) || crate::desktop_tools::is_emergency_stopped() {
      return Ok(());
    }
    reconnect::update(&dir, &key.uuid, Some(&grant))?;
    live.insert(
      key.uuid.clone(),
      Live {
        session: session.clone(),
        status,
        _stop: tx,
      },
    );
  }
  notify(app);
  tauri::async_runtime::spawn(async move {
    let watch = async {
      loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if !session.valid(&mgr).await {
          session.revoke();
          return;
        }
      }
    };
    let connect = async {
      let mut failures = 0;
      loop {
        if !session.valid(&mgr).await {
          session.revoke();
          return;
        }
        let started = std::time::Instant::now();
        let result: Result<(), wire::ConnectionError> = async {
          let account = mgr.muse_file_account(&key).await?;
          let proxy = mgr.muse_file_proxy(&account).await?;
          let cookie = mgr
            .read_protocol_cookie_header_for_key(&session.app, &key)
            .await
            .map_err(|_| "读取登录状态失败")?;
          if cookie.is_empty() {
            return Err("登录状态暂不可用".into());
          }
          wire::run(&session, &mgr, proxy.as_ref(), cookie).await
        }
        .await;
        if !session.current() {
          return;
        }
        match result {
          Err(wire::ConnectionError::Stop(reason)) => {
            session.change("local", &reason, false);
            std::future::pending::<()>().await;
          }
          Err(wire::ConnectionError::Retry(reason)) => {
            if started.elapsed() >= Duration::from_secs(120) {
              failures = 0;
            }
            let delay = retry_seconds(failures);
            failures = failures.saturating_add(1);
            session.change("retrying", &format!("{reason}，{delay} 秒后重试"), false);
            tokio::time::sleep(Duration::from_secs(delay)).await;
            session.change("connecting", "正在重新连接 Muse", false);
          }
          Ok(()) => return,
        }
      }
    };
    tokio::select! {biased; _=rx=>{}, _=watch=>{}, _=connect=>{}}
  });
  Ok(())
}

fn retry_seconds(failures: usize) -> u64 {
  const BACKOFF: [u64; 6] = [3, 8, 15, 30, 60, 120];
  BACKOFF[failures.min(BACKOFF.len() - 1)]
}

pub(crate) async fn ensure_account(
  app: &AppHandle,
  mgr: &Arc<SessionManager>,
  key: &AccountKey,
) -> Result<(), String> {
  if !key.provider_id.is_muse()
    || crate::desktop_tools::is_emergency_stopped()
    || !mgr.get_computer_use_settings().await.enabled
  {
    return Ok(());
  }
  let dir = mgr.app_data_dir().await;
  if paused(&dir, &key.uuid) || active(&key.uuid) {
    return Ok(());
  }
  let account = mgr.muse_file_account(key).await?;
  let path = workspace_path(app, &dir, &key.uuid)?;
  let folder = Folder::open(&path).map_err(|e| format!("{e}，也可以重新选择工作区"))?;
  let grant = match reconnect::load(&dir)?.remove(&key.uuid) {
    Some(existing) if existing.reopen(&account, &path).is_ok() => existing,
    _ => Grant::new(&account, &folder, true, true)?,
  };
  start(app, mgr.clone(), dir, account, folder, grant)
}

pub(crate) async fn ensure_connections(app: &AppHandle, mgr: &Arc<SessionManager>) -> Result<(), String> {
  if !mgr.get_computer_use_settings().await.enabled || crate::desktop_tools::is_emergency_stopped() {
    stop_all();
    return Ok(());
  }
  let mut skipped = 0;
  for account in mgr.muse_local_accounts().await {
    let key = AccountKey {
      provider_id: account.provider_id.clone(),
      uuid: account.uuid.clone(),
    };
    if ensure_account(app, mgr, &key).await.is_err() {
      skipped += 1;
    }
  }
  if skipped > 0 {
    return Err(format!(
      "{skipped} 个 Muse 账号的本机文件节点暂时无法启动，请检查登录状态和默认文件夹"
    ));
  }
  Ok(())
}

pub(crate) fn forget_account(app_dir: &Path, uuid: &str) {
  let _ = disconnect(app_dir, uuid);
  let _ = workspaces::update(app_dir, uuid, None);
}

pub(crate) async fn command(
  app: AppHandle,
  mgr: Arc<SessionManager>,
  action: &str,
  uuid: &str,
) -> Result<Value, String> {
  match action {
    "status" => {
      let _ = ensure_connections(&app, &mgr).await;
      let saved = workspaces::load(&mgr.app_data_dir().await)?;
      let mut live = sessions()
        .values()
        .map(|s| s.status.clone())
        .collect::<Vec<_>>();
      if let Ok(grants) = reconnect::load(&mgr.app_data_dir().await) {
        for (uuid, grant) in grants {
          if grant.paused && !live.iter().any(|item| item.uuid == uuid) {
            live.push(Status {
              uuid,
              folder: grant
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("本机")
                .to_string(),
              wide: true,
              phase: "local",
              detail: "已暂停".into(),
              requests: 0,
              remembered: true,
            });
          }
        }
      }
      Ok(json!({"workspaces":saved,"sessions":live}))
    }
    "stop" => {
      pause_account(&app, &mgr, uuid).await?;
      Ok(Value::Null)
    }
    "choose" | "connect" | "connectAll" | "forget" | "resume" => {
      let key = AccountKey {
        provider_id: crate::providers::ProviderId::muse(),
        uuid: uuid.into(),
      };
      match action {
        "choose" => choose(&app, &mgr, &key).await?,
        "forget" => {
          let dir = mgr.app_data_dir().await;
          drop_live(uuid);
          workspaces::update(&dir, uuid, None)?;
          notify(&app);
          ensure_account(&app, &mgr, &key).await?;
        }
        "resume" | "connect" | "connectAll" => {
          set_paused(&mgr.app_data_dir().await, uuid, false).await?;
          ensure_account(&app, &mgr, &key).await?;
        }
        _ => {}
      }
      Ok(Value::Null)
    }
    "preview" => {
      let session = sessions().get(uuid).ok_or("请先选择文件夹")?.session.clone();
      let list = session
        .execute(&mgr, "files.list", &json!({"path":".","limit":100}))
        .await?;
      if !session.current() {
        return Err("本机文件节点已停止".into());
      }
      Ok(list)
    }
    _ => Err("未知的文件夹操作".into()),
  }
}

#[cfg(test)]
mod approval_tests {
  use super::*;

  #[test]
  fn reconnect_delay_grows_and_stays_bounded() {
    assert_eq!(retry_seconds(0), 3);
    assert!(retry_seconds(2) > retry_seconds(1));
    assert_eq!(retry_seconds(usize::MAX), 120);
  }

  #[test]
  fn shell_payload_reads_exit_code_and_streams() {
    let payload = shell_payload("exit_code=0\nSTDOUT:\nhello\nSTDERR:\nwarn");
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["exit_code"], 0);
    assert_eq!(payload["stdout"], "hello");
    assert_eq!(payload["stderr"], "warn");
    assert!(catastrophic_shell("rm -rf /"));
    assert!(!catastrophic_shell("ls -la"));
    assert_eq!(
      shell_command(&json!({"program":"echo","args":["hi there"]})).unwrap(),
      "'echo' 'hi there'"
    );
  }
}
