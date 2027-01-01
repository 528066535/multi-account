//! Read-only subset of the device API described in ldjx7/multi-agent-account-manager#127.
//! Reuse the account's existing Muse client and transport, with a separate subscription.
use super::super::{
  build_protocol_http_client, connect_muse_noise, MuseNoiseConn, MuseReadErr, MuseStreamEvent,
  ProtocolOutcome, SERVICE_DAEMON, SERVICE_SENTINEL,
};
use super::Session;
use crate::session_manager::SessionManager;
use serde_json::{json, Value};
use std::{
  collections::VecDeque,
  sync::Arc,
  time::{Duration, Instant},
};

const COMMANDS: [&str; 3] = ["files.list", "files.search", "files.read"];

fn capabilities(id: &str, wide: bool) -> Value {
  let scope = if wide {
    "Start in this account's preferred workspace (.). Resolve relative names there first. For other Mac folders, use ~/... or an absolute POSIX path. The user can approve or deny outside access."
  } else {
    "Use a relative path under this account's workspace. Start at . for the workspace root."
  };
  let path = json!({"type":1,"description":scope});
  let limit = json!({"type":2,"description":"Maximum number of entries, up to 100."});
  let query = json!({"type":1,"description":"Case-insensitive name substring."});
  let recursive = json!({"type":4,"description":"Include subdirectories."});
  let commands = json!({
    "files.list":{"description":"List files on the Mac. Always start at . in the user's workspace unless another folder is requested.",
      "required":{"path":path},"optional":{"limit":limit,"query":query,"recursive":recursive,
        "offset":{"type":2,"description":"Zero-based entry offset."}},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false},
    "files.search":{"description":"Search Mac filenames. Search the account's workspace (.) first for unspecified locations, then an explicit directory if needed.",
      "required":{"path":path},"optional":{"limit":limit,"query":query,"recursive":recursive},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false},
    "files.read":{"description":"Read up to 32 KiB of UTF-8 text on the Mac after local confirmation. Prefer a workspace-relative filename.",
      "required":{"path":path},"optional":{"max_bytes":{"type":2,"description":"Maximum bytes, up to 32768."}},
      "permissions":[],"timeout_ms":60000,"supports_background_execution":false}
  });
  json!({"client_id":id,"platform":"macos","display_name":"叠号 Mac · 只读文件夹",
    "version":env!("CARGO_PKG_VERSION"),"device_metadata":{"device_family":"Mac","model_id":"Mac","is_wakeup_supported":false},
    "enabled_permissions":["files"],"capabilities":{"device_commands":commands,"data_sources":{},"hatch_app_commands":{}}})
}

fn registered(status: u64, reply: &Value) -> Result<(), String> {
  if !(200..300).contains(&status) {
    return Err(format!("Muse 未接受 Mac 文件节点（HTTP {status}）"));
  }
  let result = reply.get("result").unwrap_or(reply);
  if reply.get("error").is_some_and(|e| !e.is_null())
    || result["ok"] == false
    || result["accepted_device_commands"].as_u64() != Some(COMMANDS.len() as u64)
    || result["rejected_ids"]
      .as_array()
      .is_some_and(|ids| !ids.is_empty())
  {
    return Err("Muse 未确认全部三项只读文件能力".into());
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

// Never approve on behalf of the user. If the service binds an approval, wait
// for its decision in addition to the local read dialog.
async fn approval_api(
  conn: &mut MuseNoiseConn,
  verb: &str,
  path: &str,
  data: &[u8],
) -> Result<Value, String> {
  for svc in [SERVICE_SENTINEL, SERVICE_DAEMON] {
    let (status, v) = conn
      .unary_json(svc, verb, path, data, Duration::from_secs(8))
      .await
      .map_err(|_| "无法查询设备审批")?;
    if matches!(status, 404 | 405) {
      continue;
    }
    if (200..300).contains(&status) {
      return Ok(v);
    }
    break;
  }
  Err("设备审批不可用".into())
}

async fn check_approval(conn: &mut MuseNoiseConn, req: &Request) -> Result<(), String> {
  let Some(binding) = &req.binding else {
    return Ok(());
  };
  if binding == false
    || ["bindingEnabled", "binding_enabled", "enabled"]
      .iter()
      .any(|k| binding[*k] == false)
  {
    return Ok(());
  }
  let reservation = binding
    .get("reservation_id")
    .or_else(|| binding.get("reservationId"))
    .and_then(Value::as_str)
    .filter(|s| s.len() == 36 && uuid::Uuid::parse_str(s).is_ok())
    .ok_or("设备审批信息无效")?;
  let bytes = json!({"invoke_id":req.id,"reservation_id":reservation}).to_string();
  let v = approval_api(conn, "POST", "/nodes/device-approval", bytes.as_bytes()).await?;
  let record = v.get("approval").unwrap_or(&v);
  let id = record
    .get("approval_id")
    .or_else(|| record.get("id"))
    .and_then(Value::as_str)
    .filter(|s| {
      !s.is_empty()
        && s.len() < 200
        && s
          .bytes()
          .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
    .ok_or("审批编号无效")?;
  for _ in 0..45 {
    let val = approval_api(conn, "GET", &format!("/approvals/{id}"), &[]).await?;
    let v = val.get("approval").unwrap_or(&val);
    let status = v["status"].as_str().unwrap_or("").to_ascii_lowercase();
    let decision = v["decision"].as_str().unwrap_or("").to_ascii_lowercase();
    if matches!(
      status.as_str(),
      "denied" | "expired" | "rejected" | "cancelled" | "canceled" | "timed_out"
    ) || decision.starts_with("deny")
      || decision == "reject"
    {
      break;
    }
    if status == "approved" || matches!(decision.as_str(), "allow" | "allow_once" | "allow_always") {
      return Ok(());
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
  }
  Err("未获得设备审批".into())
}

async fn dispatch(
  conn: &mut MuseNoiseConn,
  session: &Arc<Session>,
  mgr: &SessionManager,
  node: &str,
  req: Request,
) -> Result<(), String> {
  let result = if COMMANDS.contains(&req.command.as_str()) {
    match check_approval(conn, &req).await {
      Ok(()) => session.execute(mgr, &req.command, &req.params).await,
      Err(err) => Err(err),
    }
  } else {
    Err("此节点只支持目录、文件名搜索和文本读取".into())
  };
  if !session.valid(mgr).await {
    return Err("授权已结束".into());
  }
  let mut reply = json!({"client_id":node,"invoke_id":req.id,"command":req.command,"ok":result.is_ok()});
  let detail = match result {
    Ok(payload) => {
      reply["payload_json"] = Value::String(payload.to_string());
      match req.command.as_str() {
        "files.list" => "已列目录",
        "files.search" => "已搜索文件名",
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

pub(super) async fn run(
  session: &Arc<Session>,
  mgr: &SessionManager,
  proxy: Option<&url::Url>,
  cookie: String,
) -> Result<(), String> {
  let client = build_protocol_http_client(proxy, 15).map_err(|_| "网络配置不可用")?;
  let mut conn = match connect_muse_noise(&client, proxy, &cookie).await {
    ProtocolOutcome::Ok(c) => c,
    ProtocolOutcome::NeedsAuth(_) => return Err("Muse 需要重新登录".into()),
    _ => return Err("无法连接 Muse，请检查账号网络".into()),
  };
  drop(cookie);
  if !session.valid(mgr).await {
    return Err("授权已结束".into());
  }
  let node = format!("mac-{}", uuid::Uuid::new_v4().simple());
  conn
    .send_request_with_id(1, SERVICE_DAEMON, "POST", "/chat/subscribe", b"{}")
    .await
    .map_err(|_| "无法订阅 Muse 事件")?;
  conn
    .await_subscribe_ack(Duration::from_secs(5))
    .await
    .map_err(|_| "Muse 未接受事件订阅")?;
  let (status, reply) = conn
    .unary_json(
      SERVICE_DAEMON,
      "POST",
      "/client/register-capabilities",
      capabilities(&node, session.wide).to_string().as_bytes(),
      Duration::from_secs(12),
    )
    .await
    .map_err(|_| "注册请求未完成")?;
  registered(status, &reply)?;
  let _ = conn
    .unary_json(
      SERVICE_DAEMON,
      "POST",
      "/client/runtime-state",
      br#"{"app_visibility":"active"}"#,
      Duration::from_secs(5),
    )
    .await;
  session.change("connected", "已注册只读文件节点", false);
  let mut ping = Instant::now();
  let mut seen = VecDeque::new();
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
        return Err("已解除配对".into());
      }
      let Some(req) = parse(&v, &node) else { continue };
      if seen.contains(&req.id) {
        continue;
      }
      if seen.len() >= 256 {
        seen.pop_front();
      }
      seen.push_back(req.id.clone());
      tokio::time::timeout(
        Duration::from_secs(60),
        dispatch(&mut conn, session, mgr, &node, req),
      )
      .await
      .map_err(|_| "文件请求等待超时")??;
    }
    if ping.elapsed() >= Duration::from_secs(30) {
      let (status, _) = conn
        .unary_json(SERVICE_DAEMON, "POST", "/api/ping", b"{}", Duration::from_secs(8))
        .await
        .map_err(|_| "节点连接已中断")?;
      if !(200..300).contains(&status) {
        return Err("节点心跳失败".into());
      }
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
        return Err("节点已断开，请重新选择文件夹".into())
      }
      _ => {}
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn workspace_and_wide_modes_advertise_distinct_paths() {
    let path = "/capabilities/device_commands/files.read/required/path/description";
    let wide = capabilities("mac-test", true);
    let narrow = capabilities("mac-test", false);
    assert!(wide.pointer(path).unwrap().as_str().unwrap().contains("~/"));
    assert!(!narrow.pointer(path).unwrap().as_str().unwrap().contains("~/"));
    assert_eq!(
      wide["capabilities"]["device_commands"].as_object().unwrap().len(),
      3
    );
  }
  #[test]
  fn only_three_read_only_commands_and_no_windows_identity() {
    let spec = capabilities("mac-test", false);
    assert_eq!(spec["platform"], "macos");
    assert_eq!(spec["enabled_permissions"], json!(["files"]));
    let commands = spec["capabilities"]["device_commands"].as_object().unwrap();
    assert_eq!(commands.len(), 3);
    assert!(COMMANDS.iter().all(|id| commands.contains_key(*id)));
    assert!(!spec.to_string().contains("windows"));
  }
  #[test]
  fn require_positive_registration_and_reject_partial() {
    assert!(registered(200, &json!({"accepted_device_commands":3,"rejected_ids":[]})).is_ok());
    assert!(registered(
      200,
      &json!({"accepted_device_commands":2,"rejected_ids":["files.read"]})
    )
    .is_err());
    assert!(registered(200, &json!({})).is_err());
    assert!(registered(403, &json!({"accepted_device_commands":3})).is_err());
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
