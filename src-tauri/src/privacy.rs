//! Local-only, bounded destination history. No persistence and no request bodies.
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

const LIMIT: usize = 300;

#[derive(Clone, serde::Serialize)]
pub struct Visit {
  time: u64,
  host: String,
  purpose: &'static str,
}

static HISTORY: Mutex<VecDeque<Visit>> = Mutex::new(VecDeque::new());

pub fn publisher_url(raw: &str) -> bool {
  Url::parse(raw)
    .ok()
    .and_then(|u| u.host_str().map(is_publisher))
    .unwrap_or(false)
}

fn is_publisher(host: &str) -> bool {
  let h = host.trim_end_matches('.').to_ascii_lowercase();
  ["diehao.top", "ldjx7.dpdns.org", "diehao.ldjx7.qzz.io"]
    .iter()
    .any(|base| h == *base || h.ends_with(&format!(".{base}")))
}

pub fn history(clear: bool) -> Vec<Visit> {
  let mut log = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
  if clear {
    log.clear();
  }
  log.iter().rev().cloned().collect()
}

// Only accept parsed host components. Never fall back to displaying unparsed input.
fn display_host(raw: &str) -> Option<String> {
  let host = raw.trim_end_matches('.').to_ascii_lowercase();
  if host.is_empty()
    || host.len() > 253
    || !host
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
  {
    return None;
  }
  if let Ok(ip) = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
    return (!ip.is_loopback()).then(|| ip.to_string());
  }
  if host.contains([':', '[', ']']) || host == "localhost" || host.ends_with(".localhost") {
    return None;
  }
  Some(
    host
      .split('.')
      .map(|s| {
        if s.len() >= 24 || (s.len() >= 14 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
          "…"
        } else {
          s
        }
      })
      .collect::<Vec<_>>()
      .join("."),
  )
}

pub fn host(raw: &str, purpose: &'static str) {
  let Some(host) = display_host(raw) else {
    return;
  };
  let time = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default()
    .as_millis() as u64;
  let mut log = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
  if log.len() >= LIMIT {
    log.pop_front();
  }
  log.push_back(Visit { time, host, purpose });
}

pub fn visit(url: &Url, purpose: &'static str) {
  if matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
    if let Some(h) = url.host_str() {
      host(h, purpose);
    }
  }
}

pub fn proxy_target(method: &str, target: &str) {
  let parsed = if method.eq_ignore_ascii_case("CONNECT") {
    Url::parse(&format!("https://{target}"))
  } else {
    Url::parse(target)
  };
  if let Ok(u) = parsed {
    visit(&u, "代理连接");
  }
}

// Build once, preserving the selected client, proxy, timeout and streaming body.
pub trait Audited {
  fn send_local(
    self,
    purpose: &'static str,
  ) -> impl std::future::Future<Output = Result<reqwest::Response, reqwest::Error>> + Send;
}

impl Audited for reqwest::RequestBuilder {
  async fn send_local(self, purpose: &'static str) -> Result<reqwest::Response, reqwest::Error> {
    let (client, req) = self.build_split();
    let req = req.map_err(reqwest::Error::without_url)?;
    let initial = req.url().host_str().map(str::to_owned);
    visit(req.url(), purpose);
    let res = client.execute(req).await.map_err(reqwest::Error::without_url)?;
    if res.url().host_str() != initial.as_deref() {
      visit(res.url(), "重定向");
    }
    Ok(res)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn strips_private_values_and_bounds_history() {
    assert_eq!(display_host("127.0.0.1"), None);
    assert_eq!(display_host("example.com/path"), None);
    assert_eq!(display_host("user:pass@example.com"), None);
    assert_eq!(
      display_host("123456789012345678901234.api.example.com").as_deref(),
      Some("….api.example.com")
    );
    for _ in 0..=LIMIT {
      visit(
        &Url::parse("https://user:pass@EXAMPLE.net:4141/hidden?key=private#more").unwrap(),
        "测试",
      );
    }
    let log = history(false);
    assert_eq!(log.len(), LIMIT);
    assert!(log.iter().any(|v| v.host == "example.net"));
    let text = serde_json::to_string(&log).unwrap();
    for value in ["user:pass", "/hidden", "4141/", "key=", "private#"] {
      assert!(!text.contains(value));
    }
    assert!(history(true).is_empty());
  }
  #[test]
  fn official_cloud_is_off_even_if_supplied_as_a_custom_server() {
    assert!(crate::self_hosted_sync::official_server_url().is_none());
    for url in [
      "https://api.diehao.top./",
      "https://ldjx7.dpdns.org",
      "https://diehao.top/v1",
    ] {
      assert!(crate::self_hosted_sync::normalize_self_hosted_url(url).is_err());
      assert!(crate::sync_bundle::normalize_webdav_target(url, None).is_err());
    }
    assert!(!publisher_url("https://mydiehao.top"));
  }
}

#[cfg(all(test, desktop))]
#[tokio::test]
#[ignore = "explicit local verification with owner-supplied single-node subscription index"]
async fn check_private_subscriptions() {
  use crate::singbox_sidecar as sb;
  use std::io::Write;
  use std::process::{Command, Stdio};
  let path = std::env::var_os("LOCAL_SUBSCRIPTION_INDEX").unwrap();
  let links: std::collections::BTreeMap<String, String> =
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
  assert!(!links.is_empty());
  let bin = sb::resolve_singbox_binary().expect("sing-box not installed");
  let mut nodes = Vec::new();
  for link in links.values() {
    let entries = sb::fetch_subscription_nodes(link)
      .await
      .unwrap_or_else(|_| panic!("fetch failed at slot {}", nodes.len() + 1));
    assert_eq!(entries.len(), 1);
    nodes.extend(entries);
  }
  let cfg = sb::build_singbox_config(
    &nodes
      .iter()
      .enumerate()
      .map(|(i, n)| (19000 + i as u16, n, true))
      .collect::<Vec<_>>(),
    None,
  );
  let mut child = Command::new(bin)
    .args(["check", "-c", "stdin"])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
  child
    .stdin
    .take()
    .unwrap()
    .write_all(&serde_json::to_vec(&cfg).unwrap())
    .unwrap();
  assert!(child.wait().unwrap().success());
  let log = serde_json::to_string(&history(false)).unwrap();
  assert!(log.contains("拉取订阅"));
  assert!(links
    .values()
    .all(|link| !log.contains(Url::parse(link).unwrap().path())));
  println!("checked {} private subscriptions", nodes.len());
}
