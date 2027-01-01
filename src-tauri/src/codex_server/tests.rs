use super::*;

fn mock_turn() -> Turn {
  Turn {
    command: "codex".into(),
    cwd: std::env::current_dir().unwrap(),
    thread_id: None,
    prompt: "hello".into(),
    model: None,
    mcp_url: "http://127.0.0.1:32123/mcp".into(),
    mcp_token: "test-token".into(),
    images: Vec::new(),
  }
}

#[test]
fn search_catalog_is_private_and_preserves_other_models() {
  let source = json!({"identity":"private","models":[
    {"slug":"lite","use_responses_lite":true,"supports_search_tool":true,"context_window":123},
    {"slug":"other","use_responses_lite":true},
    {"slug":"no-search","use_responses_lite":true,"supports_search_tool":false},
    {"slug":"full","use_responses_lite":false}
  ]});
  let file = full_search_catalog(source.clone(), Some("lite")).unwrap();
  let path = file.path().to_owned();
  let applied: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
  let mut expected = json!({"models":source["models"]});
  expected["models"][0]["use_responses_lite"] = json!(false);
  assert_eq!(applied, expected);
  drop(file);
  assert!(!path.exists());
  for model in ["full", "no-search", "missing"] {
    assert!(full_search_catalog(source.clone(), Some(model)).is_none());
  }
}

#[test]
fn accepts_only_loopback_and_local_images() {
  let mut turn = mock_turn();
  validate_turn(&turn).unwrap();
  for invalid in ["http://127.0.0.1.example.com/mcp", "http://user@127.0.0.1/mcp", "file:///test"] {
    turn.mcp_url = invalid.to_owned();
    assert!(validate_turn(&turn).is_err());
  }
  let mut turn = mock_turn();
  turn.images.push("https://example.invalid/secret.png".into());
  assert!(validate_turn(&turn).is_err());
}

#[test]
fn unrelated_tools_and_stale_endpoints_are_not_accepted() {
  let turn = mock_turn();
  let cfg = json!({"config":{"mcp_servers":{"other":{"command":"ignored","enabled":true}}}});
  let overrides = mcp_overrides(&cfg, &turn).unwrap();
  assert_eq!(overrides["other"], json!({"enabled":false}));
  assert_eq!(overrides["diehao"]["http_headers"]["Authorization"], "Bearer test-token");
  let mut mcp = json!({"data":[{"name":"diehao","httpUrl":turn.mcp_url,"runtimeStatus":"connected"}]});
  check_mcp(&mcp, &turn.mcp_url).unwrap();
  assert!(check_mcp(&mcp, "http://127.0.0.1:22222/mcp").is_err());
  mcp["data"].as_array_mut().unwrap().push(json!({"name":"other","runtimeStatus":"connected"}));
  assert!(check_mcp(&mcp, &turn.mcp_url).is_err());
  assert!(mcp_overrides(&json!({"config":{"mcp_servers":{"diehao":{}}}}), &turn).is_err());
  assert!(!protocol_error("turn/start", &json!({"message":"secret test-token"})).contains("test-token"));
}

#[test]
fn delegates_only_this_turns_first_party_mcp_confirmation() {
  let active = json!({"threadId":"t1","turnId":"r1"});
  let approval = |method: &str| {
    json!({
      "id":4,"method":method,
      "params":{"threadId":"t1","turnId":"r1","serverName":"diehao","mode":"form",
        "_meta":{"codex_approval_kind":"mcp_tool_call"},"requestedSchema":{"properties":{}}}
    })
  };
  let reply = |packet: Value| answer_request(&packet, Some(&active))["result"].clone();
  let allowed = approval("mcpServer/elicitation/request");
  assert_eq!(reply(allowed.clone())["action"], "accept");
  assert_eq!(answer_request(&allowed, None)["result"]["action"], "decline");
  for key in ["threadId", "turnId", "serverName", "mode"] {
    let mut packet = allowed.clone();
    packet["params"][key] = json!("other");
    assert_eq!(reply(packet)["action"], "decline");
  }
  let mut packet = allowed;
  packet["params"]["requestedSchema"]["properties"] = json!({"foo":{}});
  assert_eq!(reply(packet)["action"], "decline");
  assert_eq!(reply(approval("item/commandExecution/requestApproval"))["decision"], "decline");
  assert_eq!(reply(approval("item/fileChange/requestApproval"))["decision"], "decline");
  assert_eq!(reply(approval("item/permissions/requestApproval"))["permissions"], json!({}));
}

#[test]
fn streams_cumulative_text_and_prefers_the_final_message() {
  let mut text = ReplyText::default();
  let delta = |id: &str, s: &str| json!({"itemId":id,"delta":s});
  let event = "item/agentMessage/delta";
  assert_eq!(text.update(event, &delta("1", "测")), Some("测"));
  assert_eq!(text.update(event, &delta("1", "试")), Some("测试"));
  assert_eq!(text.update("item/reasoning/textDelta", &delta("1", "ignore")), None);
  assert_eq!(text.update(event, &delta("2", "结")), Some("结"));
  let done = json!({"status":"completed","items":[{"type":"agentMessage","text":"结果"}]});
  assert_eq!(text.finish(&done).unwrap(), "结果");
  for status in ["failed", "interrupted", "cancelled"] {
    assert!(ReplyText::default().finish(&json!({"status":status})).is_err());
  }
}

#[test]
fn concurrent_resume_of_the_same_thread_is_rejected() {
  let mut turn = mock_turn();
  turn.thread_id = Some("duplicate".into());
  let first = Lease::take(&turn).unwrap();
  assert!(Lease::take(&turn).is_err());
  drop(first);
  assert!(Lease::take(&turn).is_ok());
}

// Run the real CLI with a separate child test process so changing HOME cannot
// affect parallel tests. The fixture never consults a personal model account.
#[tokio::test]
#[ignore = "requires Codex app-server, Python 3 and loopback sockets"]
async fn loopback_roundtrip() {
  let Ok(url) = std::env::var("DIEHAO_TEST_CODEX_URL") else {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/test-codex-server.py");
    let status =
      Command::new("python3").arg(script).arg(std::env::current_exe().unwrap()).status().await.unwrap();
    assert!(status.success());
    return;
  };
  let home = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
  assert!(home.file_name().unwrap().to_string_lossy().starts_with("diehao-codex-test-"));
  assert_eq!(home.join("project"), std::env::current_dir().unwrap());
  assert!(std::fs::read_to_string(home.join("config.toml"))
    .unwrap()
    .contains(&format!("base_url=\"{url}/v1\"")));
  assert!(!home.join("auth.json").exists());
  let mut thread = None;
  for i in 1..=2 {
    let (progress, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mut turn = mock_turn();
    turn.thread_id = thread.clone();
    turn.prompt = format!("fixture-prompt-{i}");
    turn.model = std::env::var("DIEHAO_TEST_CODEX_MODEL").ok();
    turn.mcp_url = format!("{url}/mcp/{i}");
    turn.mcp_token = format!("fixture-only-diehao-{i}");
    let (id, text) = run_turn(turn, progress).await.unwrap();
    assert_eq!(text, format!("answer-{i}"));
    assert_eq!(received.try_recv().unwrap(), "answer-");
    assert_eq!(received.try_recv().unwrap(), text);
    if let Some(previous) = thread {
      assert_eq!(id, previous);
    }
    thread = Some(id);
  }
  shutdown();
}

// Two deltas are deliberately delivered before turn/start answers. The fake
// server then stays silent. Dropping the public future must write the exact
// interrupt RPC to its stdin, rather than relying on the next model event.
#[cfg(unix)]
#[tokio::test]
async fn dropped_turn_interrupts_a_silent_server() {
  let mut turn = mock_turn();
  turn.command = "diehao-test-cancel".into();
  let script = r#"
    reply() { IFS= read -r line || exit 1; printf '%s\n' "$1"; }
    reply '{"id":1,"result":{}}'
    IFS= read -r initialized
    reply '{"id":2,"result":{"config":{}}}'
    reply '{"id":3,"result":{"thread":{"id":"t"},"sandbox":{"type":"readOnly","networkAccess":false}}}'
    reply '{"id":4,"result":{"data":[{"name":"diehao","runtimeStatus":"connected","httpUrl":"http://127.0.0.1:32123/mcp"}]}}'
    reply '{"method":"item/agentMessage/delta","params":{"threadId":"other","turnId":"r","itemId":"i","delta":"ignore"}}'
    printf '%s\n' '{"method":"item/agentMessage/delta","params":{"threadId":"t","turnId":"r","itemId":"i","delta":"hello"}}'
    printf '%s\n' '{"id":5,"result":{"turn":{"id":"r"}}}'
    IFS= read -r interrupt
    printf '%s\n' "$interrupt" >&2
    printf '%s\n' '{"id":6,"result":{}}'
  "#;
  let mut child = Command::new("/bin/sh")
    .args(["-c", script])
    .kill_on_drop(true)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
  let mut received = BufReader::new(child.stderr.take().unwrap()).lines();
  let server = Server {
    command: turn.command.clone(),
    cwd: turn.cwd.clone(),
    tx: child.stdin.take().unwrap(),
    rx: BufReader::new(child.stdout.take().unwrap()).lines(),
    child,
    seq: 0,
    starting: None,
    running: None,
    pending: VecDeque::new(),
  };
  pool().idle.push((0, server));
  let (progress, mut stream) = tokio::sync::mpsc::unbounded_channel();
  let mut future = Box::pin(run_turn(turn, progress));
  let deadline = Duration::from_secs(5);
  tokio::select! {
    text = timeout(deadline, stream.recv()) => assert_eq!(text.unwrap().as_deref(), Some("hello")),
    result = &mut future => panic!("fixture terminated early: {result:?}"),
  }
  drop(future);
  let line = timeout(deadline, received.next_line()).await.unwrap().unwrap().unwrap();
  let packet: Value = serde_json::from_str(&line).unwrap();
  assert_eq!(packet["method"], "turn/interrupt");
  assert_eq!(packet["params"], json!({"threadId":"t","turnId":"r"}));
}
