//! Device-local node identity. A saved workspace is enough to restore the Mac file node.
use super::scope::Folder;
use crate::storage::AccountRecord;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
  collections::BTreeMap,
  fs,
  io::{ErrorKind, Write},
  path::{Path, PathBuf},
};

const FILE: &str = "muse-folder-reconnect.json";
const ERROR: &str = "无法更新本机文件自动重连设置";
pub(super) type Grants = BTreeMap<String, Grant>;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Grant {
  owner: String,
  pub(super) path: PathBuf,
  directory: (u64, u64),
  pub wide: bool,
  pub automatic_reads: bool,
  pub node: uuid::Uuid,
  #[serde(default)]
  pub paused: bool,
}

fn owner(account: &AccountRecord) -> String {
  let email = account
    .account_email
    .as_deref()
    .unwrap_or_default()
    .trim()
    .to_lowercase();
  let identity = if email.is_empty() {
    account.alias.trim()
  } else {
    &email
  };
  let input = format!("{}:{}:{identity}", account.uuid, account.created_at_ms);
  format!("{:x}", Sha256::digest(input.as_bytes()))
}

impl Grant {
  pub fn new(
    account: &AccountRecord,
    folder: &Folder,
    wide: bool,
    automatic_reads: bool,
  ) -> Result<Self, String> {
    Ok(Self {
      owner: owner(account),
      path: folder.path.clone(),
      directory: folder.identity()?,
      wide,
      automatic_reads,
      node: uuid::Uuid::new_v4(),
      paused: false,
    })
  }

  pub fn reopen(&self, account: &AccountRecord, expected: &Path) -> Result<Folder, String> {
    if self.owner != owner(account) || self.path != expected {
      return Err("账号或工作区已变化，请重新连接".into());
    }
    let folder = Folder::open(expected)?;
    if self.directory != folder.identity()? {
      return Err("原目录已被替换，请重新确认工作区".into());
    }
    Ok(folder)
  }
}

pub(super) fn load(dir: &Path) -> Result<Grants, String> {
  let path = dir.join(FILE);
  let attrs = match path.symlink_metadata() {
    Ok(value) => value,
    Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Grants::new()),
    Err(_) => return Err(ERROR.into()),
  };
  use std::os::unix::fs::PermissionsExt;
  if !attrs.is_file() || attrs.permissions().mode() & 0o077 != 0 || attrs.len() > 1024 * 1024 {
    return Err("自动重连配置文件不安全，已暂停恢复".into());
  }
  serde_json::from_slice(&fs::read(path).map_err(|_| ERROR)?)
    .map_err(|_| "自动重连配置损坏，未恢复文件授权".into())
}

pub(super) fn clear(dir: &Path) -> Result<(), String> {
  match fs::remove_file(dir.join(FILE)) {
    Ok(()) => Ok(()),
    Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
    Err(_) => Err(ERROR.into()),
  }
}

// Called under the same lock as the live-session change. Never allow an old
// startup task to undo a disconnect or overwrite a newer grant.
pub(super) fn update(dir: &Path, uuid: &str, grant: Option<&Grant>) -> Result<(), String> {
  let mut entries = load(dir)?;
  if let Some(grant) = grant {
    entries.insert(uuid.to_owned(), grant.clone());
  } else if entries.remove(uuid).is_none() {
    return Ok(());
  }
  if entries.is_empty() {
    return clear(dir);
  }
  let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| ERROR)?;
  tmp
    .write_all(&serde_json::to_vec(&entries).map_err(|_| ERROR)?)
    .map_err(|_| ERROR)?;
  tmp.as_file().sync_all().map_err(|_| ERROR)?;
  tmp.persist(dir.join(FILE)).map_err(|_| ERROR)?;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn account() -> AccountRecord {
    serde_json::from_value(json!({
      "uuid":"3fd2fdb6-856c-4ab2-8735-d79f9ea57949","providerId":"muse","alias":"demo",
      "createdAtMs":42,"accountEmail":"demo@example.test","lightweightChat":true,
      "authState":"authenticated","authUpdatedAtMs":41
    }))
    .unwrap()
  }

  #[test]
  fn remembers_only_explicit_grants_and_pins_the_directory() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let path = dir.join("vpn");
    fs::create_dir(&path).unwrap();
    let mut user = account();
    super::super::workspaces::update(&dir, &user.uuid, Some(&path)).unwrap();
    assert!(load(&dir).unwrap().is_empty());
    let grant = Grant::new(&user, &Folder::open(&path).unwrap(), false, true).unwrap();
    update(&dir, &user.uuid, Some(&grant)).unwrap();
    let file = dir.join(FILE);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!fs::read_to_string(&file).unwrap().contains("demo@example.test"));
    let saved = load(&dir).unwrap().remove(&user.uuid).unwrap();
    assert_eq!(saved, grant);
    assert!(!saved.wide && saved.automatic_reads && !saved.paused);
    let mut legacy = serde_json::to_value(&grant).unwrap();
    legacy.as_object_mut().unwrap().remove("paused");
    let restored: Grant = serde_json::from_value(legacy).unwrap();
    assert!(!restored.paused);
    assert!(saved.reopen(&user, &path).is_ok());
    assert!(saved.reopen(&user, &dir).is_err());
    user.account_email = Some("other@example.test".into());
    assert!(saved.reopen(&user, &path).is_err());
    fs::rename(&path, dir.join("old")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(saved.reopen(&account(), &path).is_err());
    update(&dir, &user.uuid, None).unwrap();
    assert!(load(&dir).unwrap().is_empty());
    assert!(super::super::workspaces::load(&dir)
      .unwrap()
      .contains_key(&user.uuid));
  }

  #[test]
  fn disconnect_is_per_account_and_corrupt_grants_do_not_restore() {
    let dir = tempfile::tempdir().unwrap();
    let folder = Folder::open(&dir.path().canonicalize().unwrap()).unwrap();
    let grant = Grant::new(&account(), &folder, true, false).unwrap();
    update(dir.path(), "a", Some(&grant)).unwrap();
    update(dir.path(), "b", Some(&grant)).unwrap();
    update(dir.path(), "a", None).unwrap();
    let entries = load(dir.path()).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries["b"].wide && !entries["b"].automatic_reads);
    fs::write(dir.path().join(FILE), b"{").unwrap();
    assert!(load(dir.path()).is_err());
    clear(dir.path()).unwrap();
    assert!(load(dir.path()).unwrap().is_empty());
  }
}
