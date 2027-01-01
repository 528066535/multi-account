//! Private, per-lease transport for the macOS cua-driver 0.73.7 daemon.
//! Approval, the user's app guard and ownership of the computer lease live in the caller.
mod schema;
pub use schema::schemas;
use schema::validate;

use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSBundle, NSString};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
  fs::{self, File},
  os::unix::fs::DirBuilderExt,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  sync::{Mutex, MutexGuard},
  time::Duration,
};
use tokio::{
  io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
  net::UnixStream,
  time::{sleep, timeout},
};

// Upstream universal release and the same release signed by WeBot's packager.
// Never trust a hash supplied by the model, the environment, or the executable's directory.
pub fn verified(binary: &Path) -> bool {
  if !binary.is_absolute() || !binary.symlink_metadata().is_ok_and(|m| m.is_file()) {
    return false;
  }
  let Ok(mut file) = File::open(binary) else {
    return false;
  };
  let mut hash = Sha256::new();
  if std::io::copy(&mut file, &mut hash).is_err() {
    return false;
  }
  let digest = format!("{:x}", hash.finalize());
  // build.rs also pins the ad hoc signed copy of the verified release, when packaged.
  option_env!("DIEHAO_BUNDLED_CUA_SHA256") == Some(digest.as_str())
    || matches!(
      digest.as_str(),
      "3bca0ed6c628c17e58d0d4fdb14b9a73defdc573994da4aac02513b80e773b05"
        | "16fc296c6af77a195844845bc65d0b94a80306954d142b539021fb2e3df3f500"
    )
}

const HOST_ID: &str = "com.ldjx.accountmanager";
const MAX_REPLY: u64 = 16 * 1024 * 1024;
const START_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

// The short synchronous lock is never held across a socket operation. An emergency
// stop can kill an in-flight native action without waiting for its RPC to finish.
static DAEMON: Mutex<Option<Daemon>> = Mutex::new(None);
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Daemon {
  child: Child,
  binary: PathBuf,
  dir: PathBuf,
  session: String,
  snapshot: Option<(String, Snapshot)>,
  last_use: std::time::Instant,
}

impl Drop for Daemon {
  fn drop(&mut self) {
    self.child.stdin.take();
    let _ = self.child.kill();
    let _ = self.child.wait();
    // This folder was atomically created for this process, never reused.
    let _ = fs::remove_dir_all(&self.dir);
  }
}

fn daemon() -> MutexGuard<'static, Option<Daemon>> {
  DAEMON.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn shutdown() {
  let retired = {
    let mut state = daemon();
    GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    state.take()
  };
  drop(retired);
}

fn generation() -> u64 {
  GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

fn spawn(binary: &Path) -> Result<Daemon, String> {
  let session = uuid::Uuid::new_v4().simple().to_string();
  let dir = PathBuf::from(format!("/private/tmp/diehao-cua-{session}"));
  fs::DirBuilder::new()
    .mode(0o700)
    .create(&dir)
    .map_err(|e| format!("创建私有驱动目录失败：{e}"))?;
  let child = Command::new(binary)
    .arg("serve")
    .arg("--socket")
    .arg(dir.join("driver.sock"))
    .args(["--embedded", "--no-overlay"])
    .env("CUA_DRIVER_EMBEDDED", "1")
    .env("CUA_DRIVER_PARENT_LIVENESS_STDIN", "1")
    .env("CUA_DRIVER_RS_HOME", &dir)
    .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "0")
    .env("CUA_DRIVER_RS_UPDATE_CHECK", "0")
    .env("CUA_DRIVER_HOST_BUNDLE_ID", HOST_ID)
    .env("CUA_DRIVER_CLICK_GAP_MS", "60")
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .map_err(|e| {
      let _ = fs::remove_dir(&dir);
      format!("启动 cua-driver 失败：{e}")
    })?;
  Ok(Daemon {
    child,
    binary: binary.into(),
    dir,
    session,
    snapshot: None,
    last_use: std::time::Instant::now(),
  })
}

async fn ensure_started(binary: &Path, epoch: u64) -> Result<(PathBuf, String, bool), String> {
  let retired = {
    let mut state = daemon();
    if let Some(d) = state.as_mut() {
      if d.binary == binary && matches!(d.child.try_wait(), Ok(None)) {
        d.last_use = std::time::Instant::now();
        return Ok((d.dir.join("driver.sock"), d.session.clone(), false));
      }
    }
    state.take()
  };
  drop(retired);
  let path = binary.to_owned();
  if !tokio::task::spawn_blocking(move || verified(&path))
    .await
    .map_err(|e| e.to_string())?
  {
    return Err("未找到通过完整性校验的 cua-driver 0.73.7".into());
  }
  let mut state = daemon();
  if generation() != epoch {
    return Err("本次电脑控制已停止".into());
  }
  let d = spawn(binary)?;
  let endpoint = (d.dir.join("driver.sock"), d.session.clone(), true);
  *state = Some(d);
  Ok(endpoint)
}

async fn read_reply(reader: impl AsyncRead + Unpin) -> Result<Value, String> {
  let mut line = Vec::new();
  BufReader::new(reader.take(MAX_REPLY + 1))
    .read_until(b'\n', &mut line)
    .await
    .map_err(|e| format!("读取桌面驱动响应失败：{e}"))?;
  if line.len() as u64 > MAX_REPLY || !line.ends_with(b"\n") {
    return Err("桌面驱动响应过大或连接中断".into());
  }
  serde_json::from_slice(&line).map_err(|_| "桌面驱动返回了无效响应".into())
}

// Cancelling a future must also cancel any already delivered native action.
struct InFlight(bool);
impl Drop for InFlight {
  fn drop(&mut self) {
    if self.0 {
      shutdown();
    }
  }
}

async fn request(binary: &Path, epoch: u64, name: &str, args: &Value) -> Result<Value, String> {
  if epoch != generation() {
    return Err("本次电脑控制已停止".into());
  }
  let (socket, session, starting) = ensure_started(binary, epoch).await?;
  let mut guard = InFlight(true);
  let mut stream = timeout(START_TIMEOUT, async {
    loop {
      if generation() != epoch {
        return Err("本次电脑控制已停止".to_owned());
      }
      match UnixStream::connect(&socket).await {
        Ok(s) => return Ok(s),
        Err(_) if starting => {
          let exited = daemon()
            .as_mut()
            .is_none_or(|d| !matches!(d.child.try_wait(), Ok(None)));
          if exited {
            return Err("桌面驱动在启动时退出".to_owned());
          }
          sleep(Duration::from_millis(30)).await;
        }
        Err(e) => return Err(format!("连接桌面驱动失败：{e}")),
      }
    }
  })
  .await
  .map_err(|_| "桌面驱动启动超时")??;
  let mut payload = serde_json::to_vec(&json!({
    "method":"call","name":name,"args":args,"session_id":session,"client_kind":"cli"
  }))
  .map_err(|e| e.to_string())?;
  payload.push(b'\n');
  // Only connection establishment is retryable: a lost reply must never repeat a click.
  let envelope = timeout(CALL_TIMEOUT, async {
    stream
      .write_all(&payload)
      .await
      .map_err(|e| format!("写入桌面驱动失败：{e}"))?;
    read_reply(stream).await
  })
  .await
  .map_err(|_| "桌面操作超时，驱动已停止。请先确认窗口状态")??;
  if epoch != generation() {
    return Err("本次电脑控制已停止".into());
  }
  if envelope["ok"] == false {
    guard.0 = false;
    return Err(format!(
      "cua-driver {name}：{}",
      envelope["error"]
        .to_string()
        .chars()
        .take(600)
        .collect::<String>()
    ));
  }
  let mut envelope = envelope;
  if envelope["ok"] != true || !envelope["result"].is_object() {
    return Err("无法识别桌面驱动响应".into());
  }
  guard.0 = false;
  Ok(envelope["result"].take())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
  pid: u32,
  id: u32,
}

struct Snapshot {
  window: Window,
  id: String,
  secure: bool,
}

fn check_window(data: &Value, target: Window) -> bool {
  data["windows"].as_array().is_some_and(|windows| {
    windows.iter().any(|w| {
      w["pid"] == target.pid && w["window_id"] == target.id && w["kind"] != "window_sharing_indicator"
    })
  })
}

fn identity(pid: Option<u32>, bundle: Option<&str>) -> Result<String, String> {
  let unknown = "无法确认目标应用身份，已拒绝操作";
  let (url, expected, name) = match pid {
    Some(pid) => {
      if pid == std::process::id()
        || pid > i32::MAX as u32
        || daemon().as_ref().is_some_and(|d| d.child.id() == pid)
      {
        return Err("禁止控制宿主或驱动本身".into());
      }
      let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32).ok_or(unknown)?;
      if app.isTerminated() {
        return Err(unknown.into());
      }
      (
        app.bundleURL().ok_or(unknown)?,
        app.bundleIdentifier().ok_or(unknown)?.to_string(),
        app.localizedName().ok_or(unknown)?.to_string(),
      )
    }
    None => {
      let id = bundle.ok_or(unknown)?;
      let url = NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))
        .ok_or(unknown)?;
      (url, id.to_owned(), String::new())
    }
  };
  let bundle_id = NSBundle::bundleWithURL(&url)
    .and_then(|b| b.bundleIdentifier())
    .ok_or(unknown)?
    .to_string();
  let path = url.path().ok_or(unknown)?.to_string();
  let app = Path::new(&path);
  if !url.isFileURL() || !path.ends_with(".app") || !expected.eq_ignore_ascii_case(&bundle_id) {
    return Err(unknown.into());
  }
  let stem = app.file_stem().and_then(|s| s.to_str()).ok_or(unknown)?;
  let label = format!("{name} {stem} {bundle_id}").trim().to_owned();
  if protected(&label) {
    return Err("不允许控制叠号自身或系统安全应用".into());
  }
  Ok(label)
}

fn protected(app: &str) -> bool {
  let clean = app.to_lowercase().replace(' ', "");
  [
    HOST_ID,
    "securityagent",
    "keychainaccess",
    "systempreferences",
    "systemsettings",
    "passwords",
    "cua-driver",
    "com.apple.loginwindow",
    "1password",
    "bitwarden",
    "系统设置",
    "系统偏好设置",
    "钥匙串访问",
    "鑰匙圈存取",
    "系統設定",
    "密码",
    "密碼",
    "叠号",
  ]
  .iter()
  .any(|id| clean.contains(id))
}

fn structured(result: &Value) -> &Value {
  result.get("structuredContent").unwrap_or(result)
}

// Resolve the OS identity before approval without querying windows or starting
// the daemon. An app-name filter is only a substring search, never an identity.
pub fn preflight_app(name: &str, args: &Value) -> Result<Option<String>, String> {
  validate(name, args)?;
  os_target(name, args)
}

fn os_target(name: &str, args: &Value) -> Result<Option<String>, String> {
  if name == "launch_app" {
    return identity(None, args["bundle_id"].as_str()).map(Some);
  }
  args["pid"]
    .as_u64()
    .map(|pid| identity(Some(pid as u32), None))
    .transpose()
}

async fn resolve_target(
  binary: &Path,
  epoch: u64,
  name: &str,
  args: &Value,
  window: Option<Window>,
) -> Result<Option<String>, String> {
  let app = os_target(name, args)?;
  let Some(target) = window else {
    return Ok(app);
  };
  let result = request(binary, epoch, "list_windows", &json!({"pid":target.pid})).await?;
  if result["isError"] == true || !check_window(structured(&result), target) {
    return Err("窗口不存在或与指定进程不匹配，请重新列出窗口".into());
  }
  Ok(app)
}

pub async fn target_app(binary: &Path, name: &str, args: &Value) -> Result<Option<String>, String> {
  let epoch = generation();
  let window = validate(name, args)?;
  let _guard = SERIAL.lock().await;
  resolve_target(binary, epoch, name, args, window).await
}

fn prepare_args(
  name: &str,
  args: &Value,
  window: Option<Window>,
  snapshot: Option<&Snapshot>,
) -> Result<Value, String> {
  let mut params = args.clone();
  let Some(window) = window else {
    return Ok(params);
  };
  if name == "get_window_state" {
    params["tree_format"] = json!("markdown");
    params["max_image_dimension"] = json!(1280);
    params["screenshot_format"] = json!("jpeg");
    params["screenshot_quality"] = json!(80);
    return Ok(params);
  }
  params["delivery_mode"] = json!("background");
  if name == "invoke_menu" {
    return Ok(params);
  }
  let read = snapshot
    .filter(|s| s.window == window)
    .ok_or("操作前请先用 get_window_state 读取目标窗口")?;
  if read.secure && matches!(name, "type_text" | "press_key" | "hotkey") {
    return Err("窗口可能包含安全输入框，请用户手动输入".into());
  }
  if let Some(token) = args["element_token"].as_str() {
    let (id, index) = token.split_once(':').ok_or("控件令牌格式错误")?;
    if id != read.id || id.is_empty() || index.is_empty() || !index.bytes().all(|c| c.is_ascii_digit()) {
      return Err("控件令牌不属于目标窗口的最新快照，请重新读取".into());
    }
    // The token carries the target window. The driver forbids an additional window_id.
    params.as_object_mut().unwrap().remove("window_id");
  }
  Ok(params)
}

fn filtered_listing(name: &str, result: &Value, requested_pid: Option<u64>) -> Result<String, String> {
  if result["isError"] == true {
    return Err("查询应用或窗口失败，请检查 macOS 权限".into());
  }
  let key = if name == "list_apps" { "apps" } else { "windows" };
  let mut rows = structured(result)[key]
    .as_array()
    .ok_or("驱动未返回可验证的应用/窗口列表")?
    .clone();
  let mut allowed = std::collections::HashMap::new();
  rows.retain(|row| {
    if row["kind"] == "window_sharing_indicator"
      || [
        "bundle_id",
        "bundleId",
        "name",
        "app_name",
        "owner_name",
        "app",
        "launch_path",
      ]
      .iter()
      .any(|key| protected(row[*key].as_str().unwrap_or("")))
    {
      return false;
    }
    let Some(pid) = row["pid"].as_u64().filter(|&n| n <= i32::MAX as u64) else {
      return false;
    };
    if requested_pid.is_some_and(|requested| requested != pid) {
      return false;
    }
    // Installed but not running apps have no process to resolve. The bundle is
    // verified again with LaunchServices before an application can be opened.
    if pid == 0 {
      return name == "list_apps" && row["bundle_id"].is_string();
    }
    // Window records normally contain localized names only. Check their real
    // process identities as well and hide rows for stale or unresolvable PIDs.
    *allowed
      .entry(pid)
      .or_insert_with(|| identity(Some(pid as u32), None).is_ok())
  });
  for row in &mut rows {
    if let Some(obj) = row.as_object_mut() {
      obj.remove("launch_path");
    }
  }
  Ok(json!({(key):rows}).to_string())
}

fn convert_output(
  name: &str,
  result: &Value,
  window: Option<Window>,
  requested_pid: Option<u64>,
) -> Result<(Value, Option<Snapshot>), String> {
  let failed = result["isError"] == true;
  let mut data = structured(result);
  let mut content = Vec::new();
  let mut snapshot = None;
  if name == "get_window_state" && !failed {
    if let Some(state) = data.pointer("/observation/state") {
      data = state;
    }
    let target = window.ok_or("未指定目标窗口")?;
    if data.get("pid").is_some_and(|pid| pid != target.pid)
      || data.get("window_id").is_some_and(|id| id != target.id)
    {
      return Err("驱动返回了其他窗口的数据，已丢弃".into());
    }
    let tree = data["tree_markdown"]
      .as_str()
      .unwrap_or_default()
      .to_ascii_lowercase();
    let secure = [
      "securetextfield",
      "secure text field",
      "password:",
      "passphrase:",
      "密码输入",
    ]
    .iter()
    .any(|flag| tree.contains(flag));
    snapshot = Some(Snapshot {
      window: target,
      id: data["snapshot_id"].as_str().unwrap_or_default().into(),
      secure,
    });
    if let Some(items) = result["content"].as_array() {
      for item in items {
        if item["type"] == "image"
          && item["data"].is_string()
          && matches!(item["mimeType"].as_str(), Some("image/jpeg" | "image/png"))
        {
          content.push(item.clone());
          break;
        }
      }
    }
  }
  let text = if matches!(name, "list_apps" | "list_windows") {
    filtered_listing(name, result, requested_pid)?
  } else if !failed && data.is_object() && result.get("structuredContent").is_some() {
    data.to_string()
  } else {
    result["content"]
      .as_array()
      .map(|items| {
        items
          .iter()
          .filter_map(|v| v["text"].as_str())
          .collect::<Vec<_>>()
          .join("\n")
      })
      .filter(|s| !s.is_empty())
      .unwrap_or_else(|| data.to_string())
  };
  content.insert(0, json!({"type":"text","text":text}));
  Ok((json!({"content":content,"isError":failed}), snapshot))
}

// Muse releases the desktop queue while it considers a reply. A window observation
// is usable once, only by the account and chat that requested it. Other accounts
// can read a new state, never inherit an observation or act on its coordinates.
fn owned_snapshot<'a>(state: Option<&'a (String, Snapshot)>, scope: &str) -> Option<&'a Snapshot> {
  state.filter(|(owner, _)| owner == scope).map(|(_, state)| state)
}

pub async fn call(binary: &Path, name: &str, args: &Value) -> Result<Value, String> {
  call_scoped(binary, name, args, "").await
}

pub async fn call_scoped(binary: &Path, name: &str, args: &Value, scope: &str) -> Result<Value, String> {
  let epoch = generation();
  let window = validate(name, args)?;
  let _guard = SERIAL.lock().await;
  resolve_target(binary, epoch, name, args, window).await?;
  let params = prepare_args(
    name,
    args,
    window,
    daemon().as_ref().and_then(|d| owned_snapshot(d.snapshot.as_ref(), scope)),
  )?;
  if name == "get_window_state" || (!scope.is_empty() && window.is_some()) {
    if let Some(state) = daemon().as_mut() {
      state.snapshot = None;
    }
  }
  let result = request(binary, epoch, name, &params).await?;
  let (output, snapshot) = convert_output(name, &result, window, args["pid"].as_u64())?;
  if let (Some(state), Some(snapshot)) = (daemon().as_mut(), snapshot) {
    state.snapshot = Some((scope.to_owned(), snapshot));
  }
  Ok(output)
}

// Keep the driver long enough for a Muse follow-up, without reserving the
// user's desktop while the model runs. Only retire the same idle session.
pub fn retire_when_idle() {
  let stamp = std::time::Instant::now();
  if let Some(d) = daemon().as_mut() {
    d.last_use = stamp;
  } else {
    return;
  }
  tokio::spawn(async move {
    sleep(Duration::from_secs(180)).await;
    let _serial = SERIAL.lock().await;
    let retired = {
      let mut current = daemon();
      if current.as_ref().is_some_and(|d| d.last_use == stamp) { current.take() } else { None }
    };
    drop(retired);
  });
}

#[cfg(test)]
mod tests;
