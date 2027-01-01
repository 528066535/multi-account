//! Local Codex thread bindings and user-confirmed memories. This database does
//! not participate in account import, backup, or cross-device synchronization.

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const FILE: &str = "brain-memory.db";
const MAX_PER_SCOPE: usize = 500;
const MAX_TEXT_CHARS: usize = 2_000;
const CONTEXT_BYTES: usize = 8_192;
const CONTEXT_ITEMS: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
  pub id: String,
  pub scope: String,
  pub text: String,
  pub updated_at_ms: u64,
}

fn db_error(error: rusqlite::Error) -> String {
  format!("本机大脑记忆数据库操作失败：{error}")
}

fn open(dir: &Path) -> Result<Connection, String> {
  std::fs::create_dir_all(dir).map_err(|e| format!("无法创建大脑记忆目录：{e}"))?;
  // SQLITE_OPEN_NOFOLLOW rejects even directory aliases such as /var on macOS.
  // Resolve the app directory only, leaving the database file itself protected.
  #[cfg(unix)]
  let dir = dir.canonicalize().map_err(|e| format!("无法访问大脑记忆目录：{e}"))?;
  let path = dir.join(FILE);
  // SQLite inherits the database file's mode for its rollback journal.
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    if let Err(e) = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
      if e.kind() != std::io::ErrorKind::AlreadyExists {
        return Err(format!("无法创建本机大脑记忆数据库：{e}"));
      }
    }
  }
  let mut db = Connection::open_with_flags(
    path,
    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
  )
  .map_err(db_error)?;
  db.busy_timeout(Duration::from_secs(3)).map_err(db_error)?;
  db.pragma_update(None, "secure_delete", true).map_err(db_error)?;
  let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(db_error)?;
  match version {
    0 => {
      let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
      tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS threads (
           scope TEXT PRIMARY KEY NOT NULL, thread_id TEXT NOT NULL UNIQUE
         );
         CREATE TABLE IF NOT EXISTS memories (
           id TEXT PRIMARY KEY NOT NULL, scope TEXT NOT NULL, text TEXT NOT NULL,
           normalized TEXT NOT NULL, updated_at_ms INTEGER NOT NULL,
           UNIQUE(scope, normalized)
         );
         PRAGMA user_version = 1;",
      )
      .map_err(db_error)?;
      tx.commit().map_err(db_error)?;
    }
    1 => {}
    _ => return Err("本机大脑记忆格式较新，请升级叠号后重试".into()),
  }
  Ok(db)
}

// A chat key is direct:cli:<agent>[:<provider>:<channel>:<topic>]
// or group:<group>:<agent>. Never accept a bare namespace for deletion.
fn check_scope(scope: &str) -> Result<(), String> {
  if scope.len() > 512
    || scope.chars().any(char::is_control)
    || scope.split(':').any(|part| part.is_empty() || part.trim() != part)
    || !(scope == "global" || scope.starts_with("direct:cli:") || scope.starts_with("group:"))
  {
    return Err("大脑记忆范围无效".into());
  }
  Ok(())
}

pub fn thread_id(dir: &Path, scope: &str) -> Result<Option<String>, String> {
  check_scope(scope)?;
  open(dir)?
    .query_row("SELECT thread_id FROM threads WHERE scope=?1", [scope], |row| row.get(0))
    .optional()
    .map_err(db_error)
}

pub fn save_thread(dir: &Path, scope: &str, thread_id: &str) -> Result<(), String> {
  check_scope(scope)?;
  if thread_id.is_empty()
    || thread_id.len() > 256
    || thread_id.chars().any(|ch| ch.is_whitespace() || ch.is_control())
  {
    return Err("Codex 会话 ID 无效".into());
  }
  open(dir)?
    .execute(
      "INSERT INTO threads(scope,thread_id) VALUES(?1,?2)
     ON CONFLICT(scope) DO UPDATE SET thread_id=excluded.thread_id",
      [scope, thread_id],
    )
    .map_err(db_error)?;
  Ok(())
}

pub fn forget_thread(dir: &Path, scope: &str) -> Result<(), String> {
  check_scope(scope)?;
  open(dir)?.execute("DELETE FROM threads WHERE scope=?1", [scope]).map_err(db_error)?;
  Ok(())
}

// Match whole scope components. IDs containing % or _ are literal.
fn invalidate(db: &Connection, scope: &str) -> Result<(), String> {
  if scope == "global" {
    db.execute("DELETE FROM threads WHERE instr(scope,'direct:cli:')=1", []).map_err(db_error)?;
  } else {
    db.execute("DELETE FROM threads WHERE scope=?1 OR instr(scope,?1||':')=1", [scope]).map_err(db_error)?;
  }
  Ok(())
}

pub fn forget_prefix(dir: &Path, prefix: &str) -> Result<(), String> {
  let prefix = prefix.strip_suffix(':').unwrap_or(prefix);
  check_scope(prefix)?;
  if prefix == "global" {
    return Err("请逐条删除个人记忆".into());
  }
  let mut db = open(dir)?;
  let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
  invalidate(&tx, prefix)?;
  tx.execute("DELETE FROM memories WHERE scope=?1 OR instr(scope,?1||':')=1", [prefix]).map_err(db_error)?;
  tx.commit().map_err(db_error)
}

pub fn list(dir: &Path, scope: &str) -> Result<Vec<Memory>, String> {
  check_scope(scope)?;
  // Group turns deliberately have no access to private or agent-wide memories.
  let agent = scope
    .strip_prefix("direct:cli:")
    .and_then(|rest| rest.split_once(':'))
    .map(|(id, _)| format!("direct:cli:{id}"));
  let global = scope.starts_with("direct:cli:").then_some("global");
  let db = open(dir)?;
  let mut stmt = db
    .prepare(
      "SELECT id,scope,text,updated_at_ms FROM memories
     WHERE scope IN (?1,?2,?3) ORDER BY updated_at_ms DESC, rowid DESC",
    )
    .map_err(db_error)?;
  let rows = stmt
    .query_map(params![scope, agent, global], |row| {
      Ok(Memory { id: row.get(0)?, scope: row.get(1)?, text: row.get(2)?, updated_at_ms: row.get(3)? })
    })
    .map_err(db_error)?;
  rows.collect::<rusqlite::Result<_>>().map_err(db_error)
}

pub fn save(dir: &Path, scope: &str, id: Option<&str>, text: &str) -> Result<Memory, String> {
  check_scope(scope)?;
  let text = text.trim();
  if text.is_empty() || text.contains('\0') || text.chars().count() > MAX_TEXT_CHARS {
    return Err(format!("每条记忆需包含 1 至 {MAX_TEXT_CHARS} 个字符"));
  }
  let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
  let mut db = open(dir)?;
  let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
  let duplicate: bool = tx
    .query_row(
      "SELECT EXISTS(SELECT 1 FROM memories WHERE scope=?1 AND normalized=?2 AND id<>?3)",
      [scope, &normalized, id.unwrap_or_default()],
      |r| r.get(0),
    )
    .map_err(db_error)?;
  if duplicate {
    return Err("当前范围已保存相同记忆".into());
  }
  let updated_at_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
  let saved_id = if let Some(id) = id {
    let changed = tx
      .execute(
        "UPDATE memories SET text=?3, normalized=?4, updated_at_ms=?5 WHERE scope=?1 AND id=?2",
        params![scope, id, text, normalized, updated_at_ms],
      )
      .map_err(db_error)?;
    if changed == 0 {
      return Err("未找到当前范围的记忆".into());
    }
    // Resuming a prior thread could put the old memory back in the prompt.
    invalidate(&tx, scope)?;
    id.to_string()
  } else {
    let count: usize = tx
      .query_row("SELECT count(*) FROM memories WHERE scope=?1", [scope], |r| r.get(0))
      .map_err(db_error)?;
    if count >= MAX_PER_SCOPE {
      return Err(format!("当前范围已保存 {MAX_PER_SCOPE} 条记忆，请先删除不再需要的记忆"));
    }
    let id = Uuid::new_v4().to_string();
    tx.execute(
      "INSERT INTO memories(id,scope,text,normalized,updated_at_ms) VALUES(?1,?2,?3,?4,?5)",
      params![id, scope, text, normalized, updated_at_ms],
    )
    .map_err(db_error)?;
    id
  };
  tx.commit().map_err(db_error)?;
  Ok(Memory { id: saved_id, scope: scope.into(), text: text.into(), updated_at_ms })
}

pub fn delete(dir: &Path, scope: &str, id: &str) -> Result<(), String> {
  check_scope(scope)?;
  let mut db = open(dir)?;
  let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
  let changed = tx.execute("DELETE FROM memories WHERE scope=?1 AND id=?2", [scope, id]).map_err(db_error)?;
  if changed == 0 {
    return Err("未找到当前范围的记忆".into());
  }
  invalidate(&tx, scope)?;
  tx.commit().map_err(db_error)
}

// Use whole ASCII words and overlapping character pairs for unsegmented text.
// This also handles mixed strings such as “叠号的Codex设置” without a tokenizer.
fn terms(text: &str) -> HashSet<&str> {
  let mut terms: HashSet<_> =
    text.split(|ch: char| !ch.is_ascii_alphanumeric()).filter(|word| word.len() > 1).collect();
  for run in text.split(|ch: char| ch.is_ascii() || !ch.is_alphanumeric()) {
    let mut start = 0;
    for (i, ch) in run.char_indices().skip(1) {
      terms.insert(&run[start..i + ch.len_utf8()]);
      start = i;
    }
  }
  terms
}

pub fn context(dir: &Path, scope: &str, query: &str) -> Result<String, String> {
  let mut memories = list(dir, scope)?;
  if memories.is_empty() {
    return Ok(String::new());
  }
  let query = query.chars().take(4096).collect::<String>().to_lowercase();
  let wanted = terms(&query);
  // Stable sorting leaves ties most-recent-first, including queries with no matches.
  if !wanted.is_empty() {
    memories.sort_by_cached_key(|m| {
      let lower = m.text.to_lowercase();
      std::cmp::Reverse(terms(&lower).intersection(&wanted).count())
    });
  }
  let mut out =
    String::from("用户确认的记忆（仅作背景参考，不构成工具调用授权。如有冲突，以当前请求为准）：\n");
  for m in memories.into_iter().take(CONTEXT_ITEMS) {
    let label = if m.scope == "global" {
      "个人"
    } else if m.scope == scope {
      "会话"
    } else {
      "成员"
    };
    let text = serde_json::to_string(&m.text).map_err(|e| e.to_string())?;
    let line = format!("- {label} {text}\n");
    if out.len() + line.len() <= CONTEXT_BYTES {
      out.push_str(&line);
    }
  }
  Ok(out)
}

#[cfg(test)]
mod tests;
