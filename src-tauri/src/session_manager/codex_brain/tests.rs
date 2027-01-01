use super::*;

fn example() -> ExternalAgentRecord {
  group_transport::normalize_external_agent_input(
    None, ExternalAgentKind::LocalCli, "大脑","","","","/Applications/Test.app/Contents/MacOS/codex",
    "exec --skip-git-repo-check --sandbox read-only --ephemeral --no-read-memories --no-subagents --ignore-user-config --color never -"
      .split_whitespace().map(str::to_owned).collect(),
    None,"",false,false,None,None,
  ).unwrap()
}

#[test]
fn migrates_the_stock_codex_entry_only() {
  let mut agent = example();
  assert!(is_codex(&agent));
  agent.args = vec!["exec".into(), "{prompt}".into()];
  assert!(is_codex(&agent));
  agent.command = "claude".into();
  assert!(!is_codex(&agent));
  agent.command = "codex".into();
  agent.args.push("--custom-flag".into());
  assert!(!is_codex(&agent));
  let agent = example();
  let tmp = std::env::temp_dir();
  let flag = legacy_flag(&tmp, &agent.id);
  assert!(enabled(&tmp, &agent));
  std::fs::write(&flag, b"classic").unwrap();
  assert!(!enabled(&tmp, &agent));
  std::fs::remove_file(flag).unwrap();
}

#[test]
fn topic_channel_and_group_boundaries_are_distinct() {
  let agent = example();
  let mut store = AccountsStoreFile::default();
  let key = agent.account_key();
  let initial = selected_scope(&store, &agent, &key, None).unwrap();
  let virtual_key = AccountKey {
    provider_id: ProviderId::api(),
    uuid: crate::storage::local_brain_channel_uuid().to_string(),
  };
  assert_ne!(
    initial,
    selected_scope(&store, &agent, &virtual_key, None).unwrap()
  );
  assert!(selected_scope(&store, &agent, &key, Some("unrelated")).is_err());
  assert!(selected_scope(&store, &agent, &example().account_key(), None).is_err());
  store.cue_direct_chats.push(CueDirectChatRecord {
    provider_id: Some(key.provider_id.clone()),
    account_uuid: key.uuid.clone(),
    active_topic_id: Some("next".into()),
    active_topic_title: None,
    thread_url: None,
    last_remote_event_id: None,
    archived_topics: vec![],
    messages: vec![],
  });
  let next = selected_scope(&store, &agent, &key, None).unwrap();
  assert_ne!(initial, next);
  let guard = Running::start(initial.clone()).unwrap();
  assert!(Running::start(initial.clone()).is_err());
  let _second = Running::start(next).unwrap();
  drop(guard);
  assert!(Running::start(initial).is_ok());
}
