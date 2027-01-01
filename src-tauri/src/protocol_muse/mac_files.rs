//! Account-scoped, opt-in macOS file sessions. No filesystem grants are persisted or synced.
mod scope;
mod wire;
mod workspaces;
use crate::session_manager::SessionManager;
use crate::storage::AccountKey;
use scope::Folder;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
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
}

struct Session {
  app: AppHandle,
  key: AccountKey,
  account: String,
  identity: Option<String>,
  folder: Arc<Folder>,
  wide: bool,
  // Set at connection time only, after disclosing the selected scope.
  automatic_reads: bool,
  // Approved external directories live only for this account's current connection.
  approved: Mutex<HashMap<PathBuf, Arc<Folder>>>,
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
pub(crate) fn stop(uuid: &str) {
  let removed = sessions().remove(uuid);
  if let Some(old) = removed {
    notify(&old.session.app)
  }
}
pub(crate) fn stop_all() {
  let old = std::mem::take(&mut *sessions());
  if let Some(entry) = old.values().next() {
    notify(&entry.session.app);
  }
}

async fn confirm(app: &AppHandle, title: &str, message: String, yes: &str) -> bool {
  let Some(win) = app.get_window("main") else {
    return false;
  };
  let (tx, rx) = oneshot::channel();
  app
    .dialog()
    .message(message)
    .title(title)
    .parent(&win)
    .buttons(MessageDialogButtons::OkCancelCustom(yes.into(), "取消".into()))
    .show(move |accepted| {
      let _ = tx.send(accepted);
    });
  rx.await.unwrap_or(false)
}

fn allow_session_reads(approved: bool, config: &crate::storage::ComputerUseSettings) -> bool {
  approved && config.enabled && config.approval_mode == crate::storage::ComputerUseApprovalMode::AutoAll
}

impl Session {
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
  async fn execute(
    self: &Arc<Self>,
    mgr: &SessionManager,
    op: &str,
    args: &Value,
  ) -> Result<Value, String> {
    if !self.valid(mgr).await {
      return Err("授权已结束".into());
    }
    let raw = match args.get("path") {
      Some(Value::String(s)) => s.as_str(),
      None if op != "files.read" => ".",
      _ => return Err("请提供文件路径".into()),
    };
    let read = op == "files.read";
    let target = self.folder.resolve(raw, self.wide, read)?;
    let path = target.relative;
    let cached = target.outside.as_ref().and_then(|dir| {
      self
        .approved
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(dir)
        .cloned()
    });
    if read && path.as_os_str().is_empty() {
      return Err("需要指明文件名".into());
    }
    let automatic = allow_session_reads(self.automatic_reads, &mgr.get_computer_use_settings().await);
    if read && !automatic {
      self.change("approval", "等待你确认读取文本", false);
      let location = if target.outside.is_some() {
        "工作区外"
      } else {
        "工作区内"
      };
      let full = target.outside.as_ref().unwrap_or(&self.folder.path).join(&path);
      let message=format!("账号「{}」请求读取{}的文件\n\n{}\n\n允许后，最多 32 KB 文本将发送至 Muse 云端。请勿分享密钥或私人配置。", self.account, location, full.display());
      if !confirm(&self.app, "是否允许这一次读取？", message, "允许这一次").await {
        return Err("未获得本机用户批准".into());
      }
    } else if let Some(dir) = target.outside.as_ref().filter(|_| !automatic && cached.is_none()) {
      self.change("approval", "等待你确认访问其他目录", false);
      let message=format!("允许「{}」在本次连接期间浏览和搜索下列目录及其子目录的文件名？\n\n{}\n\n名称、相对路径和大小会发给 Muse。读取正文仍需逐次确认。",self.account,dir.display());
      if !confirm(&self.app, "访问工作区以外的目录", message, "允许浏览").await {
        return Err("用户未批准访问工作区外的目录".into());
      }
    }
    if !self.valid(mgr).await {
      return Err("授权已结束".into());
    }
    if automatic && !allow_session_reads(self.automatic_reads, &mgr.get_computer_use_settings().await) {
      return Err("审批策略已更改，请重新请求".into());
    }
    let session = self.clone();
    let requested = raw.to_owned();
    let args = args.clone();
    let op = op.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
      if !session.current() {
        return Err("授权已结束".into());
      }
      let folder = match (&target.outside, cached) {
        (None, _) => session.folder.clone(),
        (Some(_), Some(f)) => f,
        (Some(base), None) => {
          let dir = Arc::new(Folder::open(base)?);
          // Approval for reading one file never grants browsing its parent.
          if !read {
            let mut approved = session.approved.lock().unwrap_or_else(|e| e.into_inner());
            if approved.len() >= 32 {
              approved.clear();
            }
            approved.insert(base.clone(), dir.clone());
          }
          dir
        }
      };
      let mut result = match op.as_str() {
        "files.list" | "files.search" => folder.list(&path, &args, op == "files.search"),
        "files.read" => folder.read(&path, &args),
        _ => Err("只支持列目录、按文件名搜索和读取文本".into()),
      }?;
      if target.outside.is_some() {
        // Keep external results usable without exposing the expanded home path.
        result["path"] = json!(requested);
        for field in ["entries", "matches"] {
          if let Some(rows) = result.get_mut(field).and_then(Value::as_array_mut) {
            for row in rows {
              if let Some(rel) = row["path"].as_str() {
                row["path"] = json!(Path::new(&requested).join(rel));
              }
            }
          }
        }
      }
      Ok(result)
    })
    .await
    .map_err(|_| "本机文件读取失败".to_string())?
  }
}

async fn choose(app: &AppHandle, mgr: &SessionManager, key: &AccountKey) -> Result<(), String> {
  let account = mgr.muse_file_account(key).await?;
  let alias = account.alias;
  let window = app.get_window("main").ok_or("找不到叠号窗口")?;
  let dir = mgr.app_data_dir().await;
  let mut picker = app.dialog().file().set_parent(&window);
  if let Some(current) = workspaces::load(&dir)?.get(&key.uuid) {
    picker = picker.set_directory(current);
  }
  let (tx, rx) = oneshot::channel();
  picker
    .set_title(format!("选择 Muse「{alias}」的默认工作区"))
    .pick_folder(move |p| {
      let _ = tx.send(p);
    });
  let Some(selected) = rx.await.map_err(|_| "无法打开文件夹选择器")? else {
    return Ok(());
  };
  let path = selected.into_path().map_err(|_| "仅支持本机文件夹")?;
  let folder = Folder::open(&path)?;
  let current = mgr.muse_file_account(key).await?;
  if current.account_email != account.account_email || current.alias != alias {
    return Err("账号已变化，请重新选择".into());
  }
  workspaces::update(&dir, &key.uuid, Some(&folder.path))?;
  stop(&key.uuid);
  notify(app);
  Ok(())
}

async fn connect(
  app: &AppHandle,
  mgr: Arc<SessionManager>,
  key: AccountKey,
  wide: bool,
) -> Result<(), String> {
  let account = mgr.muse_file_account(&key).await?;
  let alias = account.alias;
  let dir = mgr.app_data_dir().await;
  let saved = workspaces::load(&dir)?.remove(&key.uuid);
  let path = match &saved {
    Some(path) => path.clone(),
    None if wide => app.path().home_dir().map_err(|_| "无法确定个人主目录")?,
    None => return Err("请先设置工作区".into()),
  };
  let folder = Folder::open(&path).map_err(|e| format!("{e}，也可以重新选择工作区"))?;
  let automatic_reads = allow_session_reads(true, &mgr.get_computer_use_settings().await);
  let scope = if wide {
    "所有可访问的文件夹（只读），包括工作区以外的目录"
  } else {
    "仅所选工作区及其子目录（只读）"
  };
  let (policy, button) = if automatic_reads {
    ("已选「全部自动执行」。本次连接内，该账号的所有会话都可在以上范围内自动列目录、搜索和读取文本，不会逐次询问。", "允许本次连接自动读取")
  } else {
    ("每次读取文本前都会询问。首次浏览工作区外的目录也需确认。", "连接 Muse")
  };
  let notice = format!("账号「{alias}」\n范围：{scope}\n默认目录：{}\n\n{policy}\n文件名和内容会按请求发往 Muse 云端。断开或退出后授权失效。", folder.path.display());
  if !confirm(app, "连接 Mac 工作区", notice, button).await {
    return Ok(());
  }
  let current = mgr.muse_file_account(&key).await?;
  if current.alias != alias
    || current.account_email != account.account_email
    || workspaces::load(&dir)?.get(&key.uuid) != saved.as_ref()
  {
    return Err("账号已变化，请重新选择".into());
  }
  let proxy = mgr.muse_file_proxy(&current).await?;
  let session = Arc::new(Session {
    app: app.clone(),
    key: key.clone(),
    account: alias,
    identity: current.account_email,
    folder: Arc::new(folder),
    wide,
    automatic_reads,
    approved: Mutex::new(HashMap::new()),
  });
  let (tx, rx) = oneshot::channel();
  let status = Status {
    uuid: key.uuid.clone(),
    folder: session.folder.name.clone(),
    wide,
    phase: "connecting",
    detail: "正在连接 Muse".into(),
    requests: 0,
  };
  sessions().insert(
    key.uuid.clone(),
    Live {
      session: session.clone(),
      status,
      _stop: tx,
    },
  );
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
      let result = async {
        let cookie = mgr
          .read_protocol_cookie_header_for_key(&session.app, &key)
          .await
          .map_err(|_| "读取登录状态失败")?;
        if cookie.is_empty() {
          return Err("登录状态不可用，请先刷新 Muse".to_string());
        }
        wire::run(&session, &mgr, proxy.as_ref(), cookie).await
      }
      .await;
      if let Err(message) = result {
        // A failed registration must never appear as a connected computer.
        // Keep only the explicitly selected folder for a local draft preview.
        session.change("local", &message, false);
      }
      std::future::pending::<()>().await;
    };
    tokio::select! {biased; _=rx=>{}, _=watch=>{}, _=connect=>{}}
  });
  Ok(())
}

pub(crate) fn forget_account(app_dir: &Path, uuid: &str) {
  stop(uuid);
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
      let saved = workspaces::load(&mgr.app_data_dir().await)?;
      let live = sessions().values().map(|s| s.status.clone()).collect::<Vec<_>>();
      Ok(json!({"workspaces":saved,"sessions":live}))
    }
    "stop" => {
      stop(uuid);
      Ok(Value::Null)
    }
    "choose" | "connect" | "connectAll" | "forget" => {
      let key = AccountKey {
        provider_id: crate::providers::ProviderId::muse(),
        uuid: uuid.into(),
      };
      match action {
        "choose" => choose(&app, &mgr, &key).await?,
        "forget" => {
          workspaces::update(&mgr.app_data_dir().await, uuid, None)?;
          stop(uuid);
          notify(&app);
        }
        _ => connect(&app, mgr, key, action == "connectAll").await?,
      }
      Ok(Value::Null)
    }
    "preview" => {
      let session = sessions().get(uuid).ok_or("请先选择文件夹")?.session.clone();
      let list = session
        .execute(&mgr, "files.list", &json!({"path":".","limit":100}))
        .await?;
      if !session.current() {
        return Err("授权已结束".into());
      }
      Ok(list)
    }
    _ => Err("未知的文件夹操作".into()),
  }
}

#[cfg(test)]
mod approval_tests {
  use super::*;
  use crate::storage::{ComputerUseApprovalMode, ComputerUseSettings};

  #[test]
  fn automatic_file_reads_require_connection_consent_and_live_auto_all() {
    let mut config = ComputerUseSettings {
      enabled: true,
      approval_mode: ComputerUseApprovalMode::AutoAll,
      ..Default::default()
    };
    assert!(allow_session_reads(true, &config));
    assert!(!allow_session_reads(false, &config));
    config.enabled = false;
    assert!(!allow_session_reads(true, &config));
    config.enabled = true;
    config.approval_mode = ComputerUseApprovalMode::AlwaysAsk;
    assert!(!allow_session_reads(true, &config));
    config.approval_mode = ComputerUseApprovalMode::AutoGuiAskShell;
    assert!(!allow_session_reads(true, &config));
  }
}
