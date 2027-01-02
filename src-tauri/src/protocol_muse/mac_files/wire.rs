//! Mac commands Muse can invoke on this device, including local writes and shell.
//! Reuse the account's existing Muse client and transport, with a separate subscription.
use super::super::{
  build_protocol_http_client, connect_muse_noise, MuseNoiseConn, MuseReadErr, MuseStreamEvent,
  ProtocolOutcome, SERVICE_DAEMON,
};
use super::Session;
use crate::session_manager::SessionManager;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;
use serde_json::{json, Value};
use std::{
  sync::Arc,
  time::{Duration, Instant},
};

const FILE_COMMANDS: [&str; 5] = [
  "files.list",
  "files.search",
  "files.read",
  "files.edit",
  "files.write",
];
const SHELL_COMMANDS: [&str; 2] = ["system.run", "system.run_shell"];
const COMMANDS: [&str; 7] = [
  "files.list",
  "files.search",
  "files.read",
  "files.edit",
  "files.write",
  "system.run",
  "system.run_shell",
];

fn advertised(shell: bool) -> &'static [&'static str] {
  if shell {
    &COMMANDS
  } else {
    &FILE_COMMANDS
  }
}

// This is a long-lived WebSocket subscription. A daemon HTTP endpoint can
// return a non-2xx response even when the subscription is healthy.
const PING_INTERVAL: Duration = Duration::from_secs(30);
const IDLE_LIMIT: Duration = Duration::from_secs(90);

fn heartbeat_due(since_ping: Duration, since_input: Duration) -> Result<bool, &'static str> {
  if since_input >= IDLE_LIMIT {
    return Err("文件节点连接超时");
  }
  Ok(since_ping >= PING_INTERVAL)
}

fn capabilities(id: &str, _wide: bool, shell: bool) -> Value {
  let scope = "Start in this account's preferred workspace (.). Resolve relative names there first. For other Mac folders, use ~/... or an absolute POSIX path.";
  let path = json!({"type":1,"description":scope});
  let limit = json!({"type":2,"description":"Maximum number of entries, up to 100."});
  let query = json!({"type":1,"description":"Case-insensitive name substring."});
  let recursive = json!({"type":4,"description":"Include subdirectories."});
  let text = json!({"type":1,"description":"UTF-8 text."});
  let mut commands = json!({
    "files.list":{"description":"List files on the Mac. Always start at . in the user's workspace unless another folder is requested.",
      "required":{"path":path},"optional":{"limit":limit,"query":query,"recursive":recursive,
        "offset":{"type":2,"description":"Zero-based entry offset."}},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false},
    "files.search":{"description":"Search Mac filenames. Search the account's workspace (.) first for unspecified locations, then an explicit directory if needed.",
      "required":{"path":path},"optional":{"limit":limit,"query":query,"recursive":recursive},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false},
    "files.read":{"description":"Read UTF-8 text on the Mac. If truncated is true, call again with offset set to next_offset until the whole file has been read. Prefer a workspace-relative filename.",
      "required":{"path":path},"optional":{"max_bytes":{"type":2,"description":"Maximum bytes, up to 32768."},
        "offset":{"type":2,"description":"Byte offset to continue a truncated read."}},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false},
    "files.edit":{"description":"Replace one exact unique occurrence of old_text with new_text in a UTF-8 file on the Mac. Read the file first. If old_text is missing or not unique, the file is left unchanged.",
      "required":{"path":path,"old_text":text,"new_text":text},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false},
    "files.write":{"description":"Create or overwrite a UTF-8 file on the Mac with the full content. Relative paths start at the workspace (.). Do not write the file on the cloud VM.",
      "required":{"path":path,"content":text},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false}
  });
  if shell {
    let obj = commands.as_object_mut().unwrap();
    obj.insert("system.run".into(), json!({"description":"Run a program or shell command on this Mac as the signed-in user and return stdout, stderr and exit_code. cwd defaults to the account workspace. timeout_ms defaults to 120000 and may be up to 600000.",
      "required":{},
      "optional":{"command":{"type":1,"description":"Shell command line to run with the Mac login shell."},
        "program":{"type":1,"description":"Program to run when command is omitted."},
        "args":{"type":3,"description":"Arguments for program."},
        "cwd":{"type":1,"description":"Working directory. Relative paths start at the workspace. Absolute paths and ~/ are allowed."},
        "timeout_ms":{"type":2,"description":"Kill the command after this many milliseconds. Default 120000, max 600000."},
        "timeout_secs":{"type":2,"description":"Kill the command after this many seconds. Default 120, max 600."}},
      "permissions":[],"timeout_ms":600000,"supports_background_execution":false}));
    obj.insert("system.run_shell".into(), json!({"description":"Same as system.run. Run a shell command on this Mac and return stdout, stderr and exit_code.",
      "required":{"command":{"type":1,"description":"Shell command line to run with the Mac login shell."}},
      "optional":{"cwd":{"type":1,"description":"Working directory. Relative paths start at the workspace."},
        "timeout_ms":{"type":2,"description":"Kill the command after this many milliseconds. Default 120000, max 600000."}},
      "permissions":[],"timeout_ms":600000,"supports_background_execution":false}));
  }
  json!({"client_id":id,"platform":"macos","display_name":"叠号 Mac",
    "version":env!("CARGO_PKG_VERSION"),"device_metadata":{"device_family":"Mac","model_id":"Mac","is_wakeup_supported":false},
    "enabled_permissions": if shell { json!(["files","system"]) } else { json!(["files"]) },
    "capabilities":{"device_commands":commands,"data_sources":{},"hatch_app_commands":{}}})
}

fn rejected_ids(reply: &Value) -> Vec<&str> {
  reply
    .get("result")
    .unwrap_or(reply)["rejected_ids"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .collect()
}

fn shell_only_rejection(reply: &Value) -> bool {
  let rejected = rejected_ids(reply);
  let accepted = reply
    .get("result")
    .unwrap_or(reply)["accepted_device_commands"]
    .as_u64();
  (!rejected.is_empty() && rejected.iter().all(|id| SHELL_COMMANDS.contains(id)))
    || (rejected.is_empty() && accepted == Some(FILE_COMMANDS.len() as u64))
}

fn registered(status: u64, reply: &Value, expected: usize) -> Result<(), String> {
  if !(200..300).contains(&status) {
    return Err(format!("Muse 未接受 Mac 文件节点（HTTP {status}）"));
  }
  let result = reply.get("result").unwrap_or(reply);
  let rejected = rejected_ids(reply);
  if reply.get("error").is_some_and(|e| !e.is_null()) || result["ok"] == false || !rejected.is_empty() {
    return Err(if rejected.is_empty() {
      "Muse 未确认本机文件能力".into()
    } else {
      format!("Muse 未接受这些文件命令：{}", rejected.join("、"))
    });
  }
  if result["accepted_device_commands"].as_u64() != Some(expected as u64) {
    return Err(format!(
      "Muse 只确认了 {} 项文件能力，需要 {}",
      result["accepted_device_commands"].as_u64().unwrap_or(0),
      expected
    ));
  }
  Ok(())
}

struct Request {
  id: String,
  command: String,
  params: Value,
  binding: Option<Value>,
}

fn event(v: &Value) -> &str {
  v.get("event")
    .or_else(|| v.get("method"))
    .or_else(|| v.get("type"))
    .and_then(Value::as_str)
    .unwrap_or("")
}

fn body(v: &Value) -> &Value {
  v.get("payload").or_else(|| v.get("params")).unwrap_or(v)
}

fn for_node(v: &Value, id: &str) -> bool {
  [v, body(v)].iter().all(|p| {
    ["client_id", "node_id", "target_client_id"]
      .iter()
      .all(|k| p.get(k).is_none_or(|s| s.as_str() == Some(id)))
  })
}

fn parse(v: &Value, node: &str) -> Option<Request> {
  if event(v) != "client.invoke" || !for_node(v, node) {
    return None;
  }
  let b = body(v);
  let field = |k: &str| b.get(k).or_else(|| v.get(k)).and_then(Value::as_str);
  let id = field("invoke_id").or_else(|| field("request_id"))?;
  let command = field("command_id").or_else(|| field("command"))?;
  if id.is_empty() || id.len() > 256 || command.len() > 80 {
    return None;
  }
  let params = if let Some(s) = b.get("params_json").and_then(Value::as_str) {
    serde_json::from_str(s).ok()?
  } else {
    b.get("params")
      .or_else(|| b.get("arguments"))
      .cloned()
      .unwrap_or_else(|| json!({}))
  };
  if !params.is_object() {
    return None;
  }
  let binding = [b, &params, v]
    .into_iter()
    .find_map(|p| p.get("device_approval_binding").filter(|b| !b.is_null()))
    .cloned();
  Some(Request {
    id: id.into(),
    command: command.into(),
    params,
    binding,
  })
}

async fn dispatch(
  conn: &mut MuseNoiseConn,
  session: &Arc<Session>,
  mgr: &SessionManager,
  node: &str,
  req: Request,
) -> Result<(), String> {
  let result = if COMMANDS.contains(&req.command.as_str()) {
    session.execute(mgr, &req.command, &req.params).await
  } else {
    Err("此节点只支持列目录、搜索、读取、编辑、写入文本和执行命令".into())
  };
  if !session.valid(mgr).await {
    return Err("本机文件节点已停止".into());
  }
  let mut reply = json!({"client_id":node,"invoke_id":req.id,"command":req.command,"ok":result.is_ok()});
  let detail = match result {
    Ok(payload) => {
      reply["payload_json"] = Value::String(payload.to_string());
      match req.command.as_str() {
        "files.list" => "已列目录",
        "files.search" => "已搜索文件名",
        "files.edit" => "已编辑文本",
        "files.write" => "已写入文本",
        "system.run" | "system.run_shell" => "已执行命令",
        _ => "已读取文本",
      }
    }
    Err(reason) => {
      reply["error"] = json!({"code":"permission_denied","message":reason});
      "请求未执行"
    }
  };
  let (code, _) = conn
    .unary_json(
      SERVICE_DAEMON,
      "POST",
      "/client/invoke-result",
      reply.to_string().as_bytes(),
      Duration::from_secs(12),
    )
    .await
    .map_err(|_| "结果回传连接中断")?;
  if !(200..300).contains(&code) {
    return Err(format!("结果回传失败（HTTP {code}）"));
  }
  session.change("connected", detail, true);
  Ok(())
}

pub(super) enum ConnectionError {
  Retry(String),
  Stop(String),
}

impl From<String> for ConnectionError {
  fn from(message: String) -> Self {
    Self::Retry(message)
  }
}
impl From<&str> for ConnectionError {
  fn from(message: &str) -> Self {
    Self::Retry(message.to_string())
  }
}

pub(super) async fn run(
  session: &Arc<Session>,
  mgr: &SessionManager,
  proxy: Option<&url::Url>,
  cookie: String,
) -> Result<(), ConnectionError> {
  let client = build_protocol_http_client(proxy, 15).map_err(|_| "网络配置不可用")?;
  let mut conn = match connect_muse_noise(&client, proxy, &cookie).await {
    ProtocolOutcome::Ok(c) => c,
    ProtocolOutcome::NeedsAuth(_) => return Err(ConnectionError::Stop("Muse 需要重新登录".into())),
    _ => return Err("无法连接 Muse，请检查账号网络".into()),
  };
  drop(cookie);
  if !session.valid(mgr).await {
    return Err("本机文件节点已停止".into());
  }
  let node = format!("mac-{}", session.node.simple());
  conn
    .send_request_with_id(1, SERVICE_DAEMON, "POST", "/chat/subscribe", b"{}")
    .await
    .map_err(|_| "无法订阅 Muse 事件")?;
  conn
    .await_subscribe_ack(Duration::from_secs(5))
    .await
    .map_err(|_| "Muse 未接受事件订阅")?;
  let mut shell = true;
  loop {
    let (status, reply) = conn
      .unary_json(
        SERVICE_DAEMON,
        "POST",
        "/client/register-capabilities",
        capabilities(&node, session.wide, shell)
          .to_string()
          .as_bytes(),
        Duration::from_secs(12),
      )
      .await
      .map_err(|_| "注册请求未完成")?;
    match registered(status, &reply, advertised(shell).len()) {
      Ok(()) => break,
      Err(message) if shell && (shell_only_rejection(&reply) || status == 400) => {
        let _ = message;
        shell = false;
      }
      Err(message) => {
        return Err(if status == 429 || status >= 500 {
          ConnectionError::Retry(message)
        } else {
          ConnectionError::Stop(message)
        });
      }
    }
  }
  let _ = conn
    .unary_json(
      SERVICE_DAEMON,
      "POST",
      "/client/runtime-state",
      br#"{"app_visibility":"active"}"#,
      Duration::from_secs(5),
    )
    .await;
  session.change("connected", "已注册本机文件节点", false);
  let mut ping = Instant::now();

  loop {
    if conn.ended_stream_ids.contains(&1) || conn.stream_errors.contains_key(&1) {
      return Err("Muse 订阅已结束".into());
    }
    while let Some(line) = conn.queued_sub_lines.pop_front() {
      if line.len() > 64 * 1024 {
        continue;
      }
      let Ok(v) = serde_json::from_str::<Value>(&line) else {
        continue;
      };
      if event(&v) == "node.unpaired" && for_node(&v, &node) {
        session.revoke();
        return Err(ConnectionError::Stop("已解除配对".into()));
      }
      let Some(req) = parse(&v, &node) else { continue };
      if !session.remember_request(&req.id) {
        continue;
      }
      let wait = if matches!(req.command.as_str(), "system.run" | "system.run_shell") {
        Duration::from_secs(610)
      } else {
        Duration::from_secs(60)
      };
      tokio::time::timeout(wait, dispatch(&mut conn, session, mgr, &node, req))
        .await
        .map_err(|_| "本机请求等待超时")??;
    }
    if heartbeat_due(ping.elapsed(), conn.last_ws_input.elapsed())? {
      tokio::time::timeout(Duration::from_secs(8), conn.ws.send(Message::Ping(Default::default())))
        .await
        .map_err(|_| "文件节点心跳超时")?
        .map_err(|_| "节点连接已中断")?;
      ping = Instant::now();
    }
    match conn.read_next_event(Duration::from_secs(2)).await {
      Ok(MuseStreamEvent::BodyChunk {
        stream_id: 1,
        data: body,
        end_body,
      })
      | Ok(MuseStreamEvent::Response {
        stream_id: 1,
        body,
        end_body,
        ..
      }) => {
        if end_body {
          return Err("节点连接已关闭".into());
        }
        conn.push_stream_bytes(1, &body, end_body);
        if conn
          .stream_line_bufs
          .get(&1)
          .is_some_and(|buf| buf.len() > 1024 * 1024)
        {
          return Err("订阅消息过大".into());
        }
      }
      Ok(MuseStreamEvent::Reset { stream_id: 1, .. }) | Err(MuseReadErr::Fatal(_)) => {
        return Err("节点已断开".into())
      }
      _ => {}
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn idle_subscription_pings_without_an_http_endpoint_and_retries_if_silent() {
    let seconds = Duration::from_secs;
    assert_eq!(heartbeat_due(seconds(29), seconds(29)), Ok(false));
    assert_eq!(heartbeat_due(seconds(30), seconds(30)), Ok(true));
    assert_eq!(heartbeat_due(seconds(31), seconds(1)), Ok(true));
    assert_eq!(heartbeat_due(seconds(30), seconds(89)), Ok(true));
    assert!(heartbeat_due(seconds(30), seconds(90)).is_err());
    assert!(heartbeat_due(seconds(600), seconds(600)).is_err());
  }
  #[test]
  fn workspace_paths_advertise_relative_and_absolute_access() {
    let path = "/capabilities/device_commands/files.read/required/path/description";
    let spec = capabilities("mac-test", true, true);
    assert!(spec.pointer(path).unwrap().as_str().unwrap().contains("~/"));
    assert_eq!(
      spec["capabilities"]["device_commands"].as_object().unwrap().len(),
      7
    );
  }
  #[test]
  fn file_commands_include_edit_and_write() {
    let spec = capabilities("mac-test", false, true);
    assert_eq!(spec["platform"], "macos");
    assert_eq!(spec["display_name"], "叠号 Mac");
    assert_eq!(spec["enabled_permissions"], json!(["files", "system"]));
    let commands = spec["capabilities"]["device_commands"].as_object().unwrap();
    assert_eq!(commands.len(), 7);
    assert!(COMMANDS.iter().all(|id| commands.contains_key(*id)));
    assert!(commands.contains_key("system.run"));
    assert!(!spec.to_string().contains("windows"));
    assert!(!spec.to_string().contains("只读"));
    let files_only = capabilities("mac-test", false, false);
    assert_eq!(
      files_only["capabilities"]["device_commands"]
        .as_object()
        .unwrap()
        .len(),
      5
    );
    assert_eq!(files_only["enabled_permissions"], json!(["files"]));
  }
  #[test]
  fn require_positive_registration_and_reject_partial() {
    assert!(registered(200, &json!({"accepted_device_commands":7,"rejected_ids":[]}), 7).is_ok());
    assert!(registered(
      200,
      &json!({"accepted_device_commands":3,"rejected_ids":["files.write"]}),
      7
    )
    .is_err());
    assert!(registered(200, &json!({}), 7).is_err());
    assert!(registered(403, &json!({"accepted_device_commands":7}), 7).is_err());
    assert!(shell_only_rejection(
      &json!({"accepted_device_commands":5,"rejected_ids":["system.run","system.run_shell"]})
    ));
    assert!(!shell_only_rejection(
      &json!({"accepted_device_commands":3,"rejected_ids":["files.write"]})
    ));
  }
  #[test]
  fn invocation_respects_target_and_keeps_approval() {
    let event = json!({"event":"client.invoke","payload":{"node_id":"a","invoke_id":"job",
      "command_id":"files.read","params_json":"{\"path\":\"report.txt\"}","device_approval_binding":{"enabled":true}}});
    assert!(parse(&event, "b").is_none());
    let r = parse(&event, "a").unwrap();
    assert_eq!(r.params["path"], "report.txt");
    assert_eq!(r.binding.unwrap()["enabled"], true);
    assert!(parse(&json!({"event":"chat.message","payload":event}), "a").is_none());
  }
}
