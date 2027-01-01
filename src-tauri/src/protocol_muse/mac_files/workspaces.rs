//! Local preferences only. A saved path never grants a connection.
use std::{
  collections::BTreeMap,
  fs,
  io::{ErrorKind, Write},
  os::unix::fs::OpenOptionsExt,
  path::{Path, PathBuf},
  sync::Mutex,
};

type Workspaces = BTreeMap<String, PathBuf>;
const FILE: &str = "muse-workspaces.json";
static WRITE: Mutex<()> = Mutex::new(());

pub(super) fn load(dir: &Path) -> Result<Workspaces, String> {
  match fs::read(dir.join(FILE)) {
    Ok(data) => serde_json::from_slice(&data).map_err(|_| "本机工作区设置损坏，未改动原文件".into()),
    Err(e) if e.kind() == ErrorKind::NotFound => Ok(Workspaces::new()),
    Err(_) => Err("无法读取本机工作区设置".into()),
  }
}

pub(super) fn update(dir: &Path, uuid: &str, path: Option<&Path>) -> Result<(), String> {
  let _lock = WRITE.lock().unwrap_or_else(|e| e.into_inner());
  let mut all = load(dir)?;
  if let Some(path) = path {
    if !path.is_absolute() || path.to_str().is_none() {
      return Err("需要有效的本机文件夹路径".into());
    }
    all.insert(uuid.into(), path.to_owned());
  } else if all.remove(uuid).is_none() {
    return Ok(());
  }
  let dest = dir.join(FILE);
  if all.is_empty() {
    return fs::remove_file(dest).map_err(|_| "无法清除工作区设置".to_string());
  }
  let bytes = serde_json::to_vec(&all).map_err(|_| "无法编码工作区设置")?;
  let tmp = dir.join(format!(".muse-workspaces-{}.tmp", uuid::Uuid::new_v4()));
  let mut file = fs::OpenOptions::new()
    .write(true)
    .create_new(true)
    .mode(0o600)
    .open(&tmp)
    .map_err(|_| "无法创建本机工作区设置")?;
  file
    .write_all(&bytes)
    .and_then(|_| file.sync_all())
    .and_then(|_| fs::rename(&tmp, dest))
    .map_err(|_| {
      let _ = fs::remove_file(tmp);
      "无法保存工作区设置".to_owned()
    })
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn preferences_survive_reload_without_grants_and_are_isolated() {
    let dir = std::env::temp_dir().join(format!("muse-pref-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    assert!(load(&dir).unwrap().is_empty());
    update(&dir, "a", Some(Path::new("/tmp/甲"))).unwrap();
    update(&dir, "b", Some(Path::new("/tmp/乙"))).unwrap();
    assert_eq!(load(&dir).unwrap()["a"], Path::new("/tmp/甲"));
    update(&dir, "a", None).unwrap();
    let other = load(&dir).unwrap();
    assert_eq!(other.len(), 1);
    assert_eq!(other["b"], Path::new("/tmp/乙"));
    update(&dir, "b", None).unwrap();
    assert!(!dir.join(FILE).exists());
    fs::remove_dir(dir).unwrap();
  }
}
