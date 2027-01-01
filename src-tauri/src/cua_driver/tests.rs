use super::schema::TOOLS;
use super::*;

fn sample() -> Window {
  Window { pid: 1234, id: 77 }
}

#[tokio::test]
async fn refuses_self_and_unverifiable_targets_before_dispatch() {
  let path = Path::new("/missing");
  let pid = std::process::id();
  for (name, args) in [
    ("list_windows", json!({"pid":pid})),
    ("list_windows", json!({"pid":i32::MAX})),
    ("list_windows", json!({"pid":1,"app":"Other"})),
    ("list_windows", json!({"app":"叠号"})),
    ("get_window_state", json!({"pid":pid,"window_id":1})),
    ("launch_app", json!({"bundle_id":HOST_ID})),
    ("launch_app", json!({"bundle_id":"com.apple.systempreferences"})),
  ] {
    assert!(preflight_app(name, &args).is_err());
    assert!(target_app(path, name, &args).await.is_err());
    assert!(call(path, name, &args).await.is_err());
  }
  assert!(target_app(path, "list_windows", &json!({}))
    .await
    .unwrap()
    .is_none());
  assert!(preflight_app("list_apps", &json!({})).unwrap().is_none());
}

#[test]
fn only_the_curated_background_surface_is_available() {
  assert_eq!(schemas().len(), TOOLS.len());
  for tool in schemas() {
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert!(tool["inputSchema"]["properties"].get("session").is_none());
  }
  for name in [
    "run_steps",
    "clipboard_read",
    "bring_to_front",
    "kill_app",
    "send_file",
  ] {
    assert!(validate(name, &json!({})).is_err());
  }
  for args in [
    json!({"pid":1,"window_id":2,"x":0}),
    json!({"pid":1,"window_id":2,"x":10,"y":20,"count":4}),
    json!({"pid":1,"window_id":2,"x":10,"y":20,"delivery_mode":"foreground"}),
    json!({"pid":1,"window_id":2,"x":10,"y":20,"element_token":"s00000123:1"}),
    json!({"pid":1,"window_id":2,"x":10,"y":20,"target":{"kind":"desktop"}}),
  ] {
    assert!(validate("click", &args).is_err());
  }
  for args in [
    json!({"name":"/Applications/MyNotepad.app"}),
    json!({"bundle_id":"com.apple.calculator","urls":["file:///"]}),
    json!({"bundle_id":"com.apple.calculator","additional_arguments":["--example"]}),
    json!({"bundle_id":"file:///Applications/Calculator.app"}),
  ] {
    assert!(validate("launch_app", &args).is_err());
  }
  assert!(validate("launch_app", &json!({"bundle_id":"com.apple.calculator"})).is_ok());
  assert!(validate(
    "get_window_state",
    &json!({"pid":1,"window_id":2,"screenshot_out_file":"/tmp/file"})
  )
  .is_err());
  assert!(validate(
    "get_window_state",
    &json!({"pid":1,"window_id":2,"session":"untrusted"})
  )
  .is_err());
}

#[test]
fn windows_and_element_tokens_are_bound_to_the_observed_target() {
  let w = sample();
  assert!(check_window(&json!({"windows":[{"pid":1234,"window_id":77}]}), w));
  assert!(!check_window(
    &json!({"windows":[{"pid":1234,"window_id":78},{"pid":12,"window_id":77}]}),
    w
  ));
  let result = json!({"structuredContent":{"pid":1234,"window_id":77,"snapshot_id":"s00000001","tree_markdown":"[1] Button"},
      "content":[{"type":"image","data":"dGVzdA==","mimeType":"image/jpeg"}]});
  let (out, mut snapshot) = convert_output("get_window_state", &result, Some(w), None).unwrap();
  assert_eq!(out["content"][1]["data"], "dGVzdA==");
  assert_eq!(out["isError"], false);
  let args = json!({"pid":1234,"window_id":77,"element_token":"s00000001:1"});
  let checked = validate("click", &args).unwrap();
  let p = prepare_args("click", &args, checked, snapshot.as_ref()).unwrap();
  assert_eq!(p["delivery_mode"], "background");
  assert!(p.get("window_id").is_none());
  let other = Some(Window {
    pid: w.pid,
    id: w.id + 1,
  });
  assert!(prepare_args("click", &args, other, snapshot.as_ref()).is_err());
  assert!(convert_output("get_window_state", &result, other, None).is_err());
  snapshot.as_mut().unwrap().id = "s00000002".into();
  assert!(prepare_args("click", &args, checked, snapshot.as_ref()).is_err());
  snapshot.as_mut().unwrap().secure = true;
  assert!(prepare_args(
    "type_text",
    &json!({"pid":1234,"window_id":77,"text":"hello"}),
    checked,
    snapshot.as_ref()
  )
  .is_err());
}

#[test]
fn list_filters_protected_apps_and_does_not_forward_raw_text() {
  let result = json!({"structuredContent":{"apps":[{"pid":0,"bundle_id":"com.apple.calculator","launch_path":"private"},
      {"pid":0,"bundle_id":HOST_ID},{"pid":0,"bundle_id":"com.apple.systempreferences"},{"pid":std::process::id()}]},
      "content":[{"type":"text","text":"not filtered"}]});
  let (out, _) = convert_output("list_apps", &result, None, None).unwrap();
  let parsed: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
  assert_eq!(parsed["apps"].as_array().unwrap().len(), 1);
  assert!(parsed["apps"][0].get("launch_path").is_none());
  let windows = json!({"windows":[{"pid":std::process::id(),"app_name":"unknown"},
    {"pid":1,"app":"System Settings"},{"pid":0,"app_name":"Finder"},{"pid":-1,"app_name":"Unknown"}]});
  assert_eq!(
    filtered_listing("list_windows", &windows, None).unwrap(),
    r#"{"windows":[]}"#
  );
  assert!(protected("Keychain Access"));
  assert!(protected("com.ldjx.accountmanager"));
}

#[tokio::test]
async fn protocol_requires_complete_ndjson_frames() {
  assert!(read_reply(&b"{"[..]).await.is_err());
  assert!(read_reply(&b"bad\n"[..]).await.is_err());
  let parsed = read_reply(&b"{\"ok\":true}\nignored\n"[..]).await.unwrap();
  assert_eq!(parsed["ok"], true);
}

// Explicit smoke test only. Never request another process's windows, permissions, or input.
#[tokio::test]
#[ignore = "requires the pinned macOS helper and Unix sockets"]
async fn packaged_driver_handshake_and_stop() {
  let path = PathBuf::from(std::env::var_os("DIEHAO_TEST_CUA").expect("DIEHAO_TEST_CUA missing"));
  let args = json!({"pid":std::process::id()});
  let result = request(&path, generation(), "list_windows", &args).await.unwrap();
  assert!(structured(&result)["windows"].is_array());
  let dir = daemon().as_ref().unwrap().dir.clone();
  assert!(dir.exists());
  let result = request(&path, generation(), "list_windows", &args).await.unwrap();
  assert!(structured(&result)["windows"].is_array());
  assert_eq!(daemon().as_ref().unwrap().dir, dir);
  shutdown();
  assert!(daemon().is_none());
  assert!(!dir.exists());
}

#[test]
fn window_actions_reject_another_muse_or_codex_observation() {
  let snapshot = ("muse-a".to_string(), Snapshot { window: sample(), id: "latest".into(), secure: false });
  let args = json!({"pid":1234,"window_id":77,"element_token":"latest:3"});
  for caller in ["", "muse-b", "previous-turn"] {
    let stale = owned_snapshot(Some(&snapshot), caller);
    assert!(prepare_args("click", &args, Some(sample()), stale).is_err());
  }
  let current = owned_snapshot(Some(&snapshot), "muse-a");
  let prepared = prepare_args("click", &args, Some(sample()), current).unwrap();
  assert_eq!(prepared["delivery_mode"], "background");
  assert!(prepared.get("window_id").is_none());
}
