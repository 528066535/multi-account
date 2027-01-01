use super::*;
use std::path::PathBuf;

const AGENT: &str = "direct:cli:alpha";
const TOPIC: &str = "direct:cli:alpha:cli:alpha:first";
const OTHER_TOPIC: &str = "direct:cli:alpha:api:b01:next";
const OTHER_AGENT: &str = "direct:cli:beta:cli:beta:first";
const GROUP: &str = "group:design:alpha";

struct TestDir(PathBuf);

impl TestDir {
  fn new() -> Self {
    let path = std::env::temp_dir().join(format!("diehao-test-memory-{}", Uuid::new_v4()));
    std::fs::create_dir(&path).unwrap();
    Self(path)
  }
}

impl Drop for TestDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

#[test]
fn thread_bindings_survive_reopening_and_are_unique() {
  let dir = TestDir::new();
  let path = &dir.0;
  assert_eq!(thread_id(path, TOPIC).unwrap(), None);
  assert!(save_thread(path, TOPIC, " ").is_err());
  save_thread(path, TOPIC, "thread-1").unwrap();
  assert_eq!(thread_id(path, TOPIC).unwrap().as_deref(), Some("thread-1"));
  assert!(save_thread(path, GROUP, "thread-1").is_err());
  save_thread(path, GROUP, "thread-2").unwrap();
  save_thread(path, TOPIC, "thread-3").unwrap();
  assert_eq!(thread_id(path, TOPIC).unwrap().as_deref(), Some("thread-3"));
  save(path, TOPIC, None, "新线程保留同话题的记忆").unwrap();
  forget_thread(path, TOPIC).unwrap();
  forget_thread(path, TOPIC).unwrap();
  assert_eq!(thread_id(path, TOPIC).unwrap(), None);
  assert_eq!(thread_id(path, GROUP).unwrap().as_deref(), Some("thread-2"));
  assert_eq!(list(path, TOPIC).unwrap().len(), 1);
  assert!(!path.join("accounts.db").exists());
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(path.join(FILE).metadata().unwrap().permissions().mode() & 0o077, 0);
  }
}

#[test]
fn topic_inherits_agent_and_personal_context_but_group_inherits_neither() {
  let dir = TestDir::new();
  let path = &dir.0;
  let personal = save(path, "global", None, "个人偏好").unwrap();
  let member = save(path, AGENT, None, "成员习惯").unwrap();
  save(path, TOPIC, None, "当前话题").unwrap();
  save(path, GROUP, None, "群聊备注").unwrap();
  assert_eq!(list(path, TOPIC).unwrap().len(), 3);
  assert_eq!(list(path, OTHER_TOPIC).unwrap().len(), 2);
  assert_eq!(list(path, AGENT).unwrap().len(), 2);
  assert_eq!(list(path, OTHER_AGENT).unwrap(), vec![personal.clone()]);
  assert_eq!(list(path, "global").unwrap(), vec![personal.clone()]);
  assert!(context(path, "group:design:beta", "").unwrap().is_empty());
  assert!(context(path, "group:other:alpha", "").unwrap().is_empty());
  let group = context(path, GROUP, "个人偏好").unwrap();
  assert!(group.contains("群聊备注"));
  for text in ["个人偏好", "成员习惯", "当前话题"] {
    assert!(!group.contains(text));
  }
  assert!(delete(path, GROUP, &personal.id).is_err());
  assert!(save(path, TOPIC, Some(&member.id), "不允许跨域修改").is_err());
  assert_eq!(list(path, "global").unwrap(), vec![personal]);
}

#[test]
fn edits_and_deletions_invalidate_only_affected_threads() {
  let dir = TestDir::new();
  let path = &dir.0;
  let personal = save(path, "global", None, "全局").unwrap();
  let member = save(path, AGENT, None, "  Alpha   Beta  ").unwrap();
  assert_eq!(member.text, "Alpha   Beta");
  assert!(save(path, AGENT, None, "alpha\nBETA").is_err());
  let local = save(path, TOPIC, None, "局部").unwrap();
  for (i, scope) in [GROUP, TOPIC, OTHER_TOPIC, OTHER_AGENT].iter().enumerate() {
    save_thread(path, scope, &format!("thread-{i}")).unwrap();
  }
  delete(path, TOPIC, &local.id).unwrap();
  assert!(thread_id(path, TOPIC).unwrap().is_none());
  assert!(thread_id(path, OTHER_TOPIC).unwrap().is_some());
  let changed = save(path, AGENT, Some(&member.id), "新版偏好").unwrap();
  assert_eq!(member.id, changed.id);
  assert!(thread_id(path, OTHER_TOPIC).unwrap().is_none());
  assert!(thread_id(path, OTHER_AGENT).unwrap().is_some());
  delete(path, "global", &personal.id).unwrap();
  assert!(thread_id(path, OTHER_AGENT).unwrap().is_none());
  assert!(thread_id(path, GROUP).unwrap().is_some());
  assert_eq!(list(path, TOPIC).unwrap(), vec![changed]);
}

#[test]
fn cleanup_requires_a_literal_component_boundary() {
  let dir = TestDir::new();
  let path = &dir.0;
  for invalid in ["", "global", "group:", "direct:", "direct:cli:", "group::", "group: "] {
    assert!(forget_prefix(path, invalid).is_err(), "{invalid}");
  }
  for (i, scope) in ["group:x%_:a", "group:x%_other:a", "group:xyz:a", TOPIC].iter().enumerate() {
    save_thread(path, scope, &format!("thread-{i}")).unwrap();
    save(path, scope, None, "独立内容").unwrap();
  }
  forget_prefix(path, "group:x%_:").unwrap();
  assert!(list(path, "group:x%_:a").unwrap().is_empty());
  assert!(thread_id(path, "group:x%_:a").unwrap().is_none());
  for scope in ["group:x%_other:a", "group:xyz:a", TOPIC] {
    assert_eq!(list(path, scope).unwrap().len(), 1);
    assert!(thread_id(path, scope).unwrap().is_some());
  }
}

#[test]
fn context_prioritizes_chinese_and_latin_matches_and_limits_utf8_bytes() {
  let dir = TestDir::new();
  let path = &dir.0;
  assert!(save(path, TOPIC, None, " \n ").is_err());
  assert!(save(path, TOPIC, None, &"字".repeat(MAX_TEXT_CHARS + 1)).is_err());
  save(path, "global", None, "部署叠号 Codex 时优先在本机验证。\n下一行").unwrap();
  for i in 0..30 {
    save(path, TOPIC, None, &format!("{} {i}", "无关".repeat(400))).unwrap();
  }
  let prompt = context(path, TOPIC, "codex 现在怎么部署叠号？").unwrap();
  assert!(prompt.lines().nth(1).unwrap().contains("部署叠号 Codex"));
  assert!(prompt.contains("\\n下一行"));
  assert!(prompt.len() <= CONTEXT_BYTES);
  assert!(context(path, TOPIC, "").unwrap().len() <= CONTEXT_BYTES);
}

#[test]
fn full_scope_rejects_additions_without_losing_manual_memories() {
  let dir = TestDir::new();
  let path = &dir.0;
  let first = save(path, GROUP, None, "第一条").unwrap();
  let mut db = open(path).unwrap();
  let tx = db.transaction().unwrap();
  for i in 1..MAX_PER_SCOPE {
    let text = i.to_string();
    tx.execute(
      "INSERT INTO memories(id,scope,text,normalized,updated_at_ms) VALUES(?1,?2,?1,?1,0)",
      [&text, GROUP],
    )
    .unwrap();
  }
  tx.commit().unwrap();
  assert!(save(path, GROUP, None, "超额").is_err());
  save(path, GROUP, Some(&first.id), "仍可修改").unwrap();
  assert_eq!(list(path, GROUP).unwrap().len(), MAX_PER_SCOPE);
  assert!(save(path, AGENT, None, "仍可写入其他范围").is_ok());
}

#[test]
fn simultaneous_first_writes_do_not_lose_or_duplicate_memories() {
  let dir = TestDir::new();
  let barrier = std::sync::Barrier::new(4);
  std::thread::scope(|threads| {
    for i in 0..4 {
      let (path, gate) = (&dir.0, &barrier);
      threads.spawn(move || {
        gate.wait();
        save(path, AGENT, None, &format!("唯一条目 {i}")).unwrap();
        let _ = save(path, AGENT, None, "相同条目");
      });
    }
  });
  assert_eq!(list(&dir.0, AGENT).unwrap().len(), 5);
}

#[cfg(unix)]
#[test]
fn database_file_must_not_be_a_symlink() {
  let dir = TestDir::new();
  let path = &dir.0;
  let target = path.join("other");
  std::fs::write(&target, []).unwrap();
  std::os::unix::fs::symlink(&target, path.join(FILE)).unwrap();
  assert!(save(path, AGENT, None, "不能写入其他文件").is_err());
  assert_eq!(target.metadata().unwrap().len(), 0);
}
