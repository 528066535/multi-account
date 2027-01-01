use super::{protected, Window};
use serde_json::{json, Value};

// Use the same definitions for MCP discovery and validation. In particular, never
// forward arbitrary driver properties (paths, process flags, target, session, etc.).
pub(super) const TOOLS: &[(&str, &str)] = &[
  (
    "list_apps",
    "列出 Mac 应用的名称、唯一 bundle_id、运行状态与 pid。",
  ),
  (
    "list_windows",
    "按应用名或 pid 列出窗口。后续请同时使用同一窗口的 pid 和 window_id。",
  ),
  (
    "get_window_state",
    "获取指定窗口的控件树和可选截图。行 [N] 的 element_token 为 snapshot_id:N。只使用最新读取的窗口和令牌。",
  ),
  (
    "launch_app",
    "按 list_apps 得到的准确 bundle_id 在后台打开应用，不接受路径、URL 或命令行参数。",
  ),
  (
    "click",
    "后台点击指定窗口中的 element_token，或用上次截图内的像素 x、y 点击。",
  ),
  (
    "type_text",
    "向指定窗口输入文字。可指定控件 element_token；不自动按回车。",
  ),
  (
    "press_key",
    "向指定的后台窗口发送单键，如 Return、Tab 或 Escape。",
  ),
  ("hotkey", "向指定窗口发送组合键，例 [\"cmd\",\"f\"]。"),
  (
    "scroll",
    "在指定窗口滚动，可指定 element_token 或截图内像素 x 和 y。",
  ),
  (
    "invoke_menu",
    "在后台调用指定窗口所属应用的菜单，path 为菜单标题数组。",
  ),
];

fn schema(name: &str) -> Result<Value, String> {
  let pid = json!({"type":"integer","minimum":1,"maximum":i32::MAX});
  let window = json!({"type":"integer","minimum":1,"maximum":u32::MAX});
  let word = json!({"type":"string","minLength":1,"maxLength":128});
  let words = json!({"type":"array","items":word,"minItems":1,"maxItems":16});
  let mut fields = json!({});
  let mut required = Vec::new();
  if !matches!(name, "list_apps" | "list_windows" | "launch_app") {
    fields["pid"] = pid.clone();
    fields["window_id"] = window;
    required.extend(["pid", "window_id"]);
    if !matches!(name, "get_window_state" | "invoke_menu") {
      fields["element_token"] = word.clone();
    }
    if matches!(name, "click" | "scroll") {
      let coord = json!({"type":"integer","minimum":0,"maximum":8192});
      fields["x"] = coord.clone();
      fields["y"] = coord;
    }
  }
  match name {
    "list_apps" => {}
    "list_windows" => {
      fields["app"] = word;
      fields["pid"] = pid;
      fields["on_screen_only"] = json!({"type":"boolean"});
    }
    "get_window_state" => {
      fields["query"] = word;
      fields["max_elements"] = json!({"type":"integer","minimum":1,"maximum":500});
      fields["include_screenshot"] = json!({"type":"boolean","default":true});
    }
    "launch_app" => {
      fields["bundle_id"] = word;
      required.push("bundle_id");
    }
    "click" => {
      fields["button"] = json!({"type":"string","enum":["left","right","middle"]});
      fields["count"] = json!({"type":"integer","minimum":1,"maximum":3});
    }
    "scroll" => {
      fields["direction"] = json!({"type":"string","enum":["up","down","left","right"]});
      fields["amount"] = json!({"type":"integer","minimum":1,"maximum":50});
      required.push("direction");
    }
    "type_text" => {
      fields["text"] = json!({"type":"string","minLength":1,"maxLength":16384});
      required.push("text");
    }
    "press_key" => {
      fields["key"] = word;
      required.push("key");
    }
    "hotkey" => {
      fields["keys"] = words;
      required.push("keys");
    }
    "invoke_menu" => {
      fields["path"] = words;
      required.push("path");
    }
    _ => return Err("不支持此桌面工具".into()),
  }
  Ok(json!({"type":"object","properties":fields,"required":required,"additionalProperties":false}))
}

pub fn schemas() -> Vec<Value> {
  TOOLS
    .iter()
    .map(|(name, description)| {
      json!({
        "name":name, "description":description, "inputSchema":schema(name).expect("known driver tool")
      })
    })
    .collect()
}

fn matches_field(value: &Value, rule: &Value) -> bool {
  match rule["type"].as_str() {
    Some("integer") => value.as_u64().is_some_and(|v| {
      v >= rule["minimum"].as_u64().unwrap_or(0) && v <= rule["maximum"].as_u64().unwrap_or(u64::MAX)
    }),
    Some("boolean") => value.is_boolean(),
    Some("string") => value.as_str().is_some_and(|s| {
      !s.is_empty()
        && !s.contains('\0')
        && s.chars().count() <= rule["maxLength"].as_u64().unwrap_or(128) as usize
        && rule["enum"]
          .as_array()
          .is_none_or(|variants| variants.contains(value))
    }),
    Some("array") => value.as_array().is_some_and(|a| {
      !a.is_empty()
        && a.len() <= rule["maxItems"].as_u64().unwrap_or(16) as usize
        && a.iter().all(|v| matches_field(v, &rule["items"]))
    }),
    _ => false,
  }
}

pub(super) fn validate(name: &str, args: &Value) -> Result<Option<Window>, String> {
  let spec = schema(name)?;
  let fields = args.as_object().ok_or("桌面工具参数必须为对象")?;
  for key in spec["required"].as_array().unwrap() {
    if !fields.contains_key(key.as_str().unwrap()) {
      return Err(format!("桌面工具缺少必要参数 {key}"));
    }
  }
  for (key, val) in fields {
    if !matches_field(val, &spec["properties"][key]) {
      return Err(format!("桌面工具参数无效或不受支持：{key}"));
    }
  }
  if args["pid"] == std::process::id() {
    return Err("不能操作叠号自身".into());
  }
  if name == "list_windows" && fields.contains_key("app") {
    if fields.contains_key("pid") {
      return Err("请只用 pid 或应用名称之一筛选窗口".into());
    }
    if protected(args["app"].as_str().unwrap()) {
      return Err("禁止查询受保护的应用".into());
    }
  }
  if name == "launch_app" {
    let id = args["bundle_id"].as_str().unwrap();
    if protected(id)
      || !id.contains('.')
      || !id
        .split('.')
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
      return Err("只能用有效的 macOS bundle_id 启动应用".into());
    }
  }
  if fields.contains_key("x") != fields.contains_key("y")
    || (fields.contains_key("x") && fields.contains_key("element_token"))
    || (name == "click" && !fields.contains_key("x") && !fields.contains_key("element_token"))
  {
    return Err("请使用同一窗口的 element_token 或完整的 x、y 坐标".into());
  }
  if matches!(name, "list_apps" | "list_windows" | "launch_app") {
    return Ok(None);
  }
  let pid = args["pid"].as_u64().unwrap() as u32;
  Ok(Some(Window {
    pid,
    id: args["window_id"].as_u64().unwrap() as u32,
  }))
}
