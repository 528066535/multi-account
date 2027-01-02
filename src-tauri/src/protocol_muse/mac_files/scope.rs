//! Every workspace or explicitly approved directory owns an open descriptor.
//! Resolve every component relative to an open descriptor with no symlink following.
pub(crate) mod local;
use rustix::fs::{open, openat, statat, AtFlags, Dir, FileType, Mode, OFlags};
use serde_json::{json, Value};
use std::{
  fs::File,
  io::{Read, Seek, SeekFrom},
  os::unix::fs::MetadataExt,
  path::{Component, Path, PathBuf},
};

const MAX_BYTES: usize = 32 * 1024;
const MAX_ENTRIES: usize = 1500;
const MAX_DEPTH: usize = 6;
const NO_ACCESS: &str = "超出授权范围，或该文件不支持共享";
const DIR_FAIL: &str = "无法读取这个目录，请检查路径和 macOS 文件权限";

pub(super) struct Folder {
  root: File,
  pub(super) path: PathBuf,
  pub name: String,
}

pub(super) struct Target {
  /// None uses the pinned workspace. Otherwise get consent before opening this directory.
  pub outside: Option<PathBuf>,
  pub relative: PathBuf,
}

fn visible(s: &str) -> bool {
  if s.is_empty()
    || s == "."
    || s == ".."
    || s.contains(['\\', ':'])
    || s
      .chars()
      .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
  {
    return false;
  }
  let lower = s.to_ascii_lowercase();
  !matches!(
    lower.as_str(),
    ".ssh"
      | ".gnupg"
      | ".aws"
      | ".kube"
      | ".git"
      | ".keychain"
      | ".codex"
      | ".netrc"
      | ".npmrc"
      | ".pypirc"
      | ".docker"
      | ".azure"
      | ".password-store"
      | ".git-credentials"
      | "keychains"
      | "keychain"
      | "login data"
      | "cookies.binarycookies"
      | "logins.json"
      | "key4.db"
      | "credentials"
      | "passwords"
      | "secrets"
      | "id_rsa"
      | "id_ed25519"
      | "com.ldjx.accountmanager"
      | "cookies"
      | "accounts.db"
  ) && !lower.starts_with(".env.")
    && !lower.starts_with("accounts.db-")
    && ![
      ".pem",
      ".p12",
      ".pfx",
      ".key",
      ".crt",
      ".cer",
      ".kdbx",
      ".ovpn",
      ".mobileconfig",
      ".keychain-db",
      ".env",
      ".app",
      ".photoslibrary",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn dir_flags() -> OFlags {
  OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
  if !path.is_absolute() {
    return Err(NO_ACCESS.into());
  }
  let mut normalized = PathBuf::from("/");
  for c in path.components() {
    match c {
      Component::RootDir | Component::CurDir => {}
      Component::Normal(name) if name.to_str().is_some_and(visible) => normalized.push(name),
      _ => return Err(NO_ACCESS.into()),
    }
  }
  // Standard macOS aliases. Never follow arbitrary filesystem symlinks.
  if ["/tmp", "/var", "/etc"].iter().any(|p| normalized.starts_with(p)) {
    normalized = Path::new("/private").join(normalized.strip_prefix("/").unwrap());
  }
  if normalized.starts_with("/dev") {
    return Err(NO_ACCESS.into());
  }
  Ok(normalized)
}

impl Folder {
  pub(super) fn identity(&self) -> Result<(u64, u64), String> {
    let meta = self.root.metadata().map_err(|_| DIR_FAIL)?;
    Ok((meta.dev(), meta.ino()))
  }

  pub fn open(path: &Path) -> Result<Self, String> {
    if !path.is_absolute() {
      return Err(NO_ACCESS.into());
    }
    let path = absolute_path(path)?;
    let name = path
      .file_name()
      .and_then(|n| n.to_str())
      .unwrap_or("/")
      .to_owned();
    let mut root = File::from(open("/", dir_flags(), Mode::empty()).map_err(|_| DIR_FAIL)?);
    for part in path.strip_prefix("/").map_err(|_| NO_ACCESS)?.iter() {
      root = File::from(openat(&root, part, dir_flags(), Mode::empty()).map_err(|_| DIR_FAIL)?);
    }
    Dir::read_from(&root).map_err(|_| DIR_FAIL)?;
    Ok(Self { root, path, name })
  }
  pub fn resolve(&self, raw: &str, wide: bool, read: bool) -> Result<Target, String> {
    if raw.len() > 2048 || raw.contains('\0') {
      return Err(NO_ACCESS.into());
    }
    let mut path = PathBuf::from(raw);
    if let Ok(tail) = path.strip_prefix("~") {
      path = PathBuf::from(std::env::var_os("HOME").ok_or(NO_ACCESS)?).join(tail);
    }
    let full = absolute_path(&self.path.join(path))?;
    if let Ok(rel) = full.strip_prefix(&self.path) {
      return Ok(Target {
        outside: None,
        relative: rel.to_owned(),
      });
    }
    if !wide {
      return Err("当前仅允许访问工作区。可由用户在叠号中切换到所有文件夹模式。".into());
    }
    if read {
      Ok(Target {
        outside: Some(full.parent().ok_or(NO_ACCESS)?.to_owned()),
        relative: PathBuf::from(full.file_name().ok_or(NO_ACCESS)?),
      })
    } else {
      Ok(Target {
        outside: Some(full),
        relative: PathBuf::new(),
      })
    }
  }
  #[cfg(test)]
  fn relative(&self, raw: &str) -> Result<PathBuf, String> {
    self.resolve(raw, false, false).map(|p| p.relative)
  }
  fn directory(&self, rel: &Path) -> Result<File, String> {
    let mut dir = self.root.try_clone().map_err(|_| DIR_FAIL)?;
    for c in rel.components() {
      let Component::Normal(part) = c else {
        return Err(NO_ACCESS.into());
      };
      if !part.to_str().is_some_and(visible) {
        return Err(NO_ACCESS.into());
      }
      dir = File::from(openat(&dir, part, dir_flags(), Mode::empty()).map_err(|_| DIR_FAIL)?);
    }
    Ok(dir)
  }

  pub fn list(&self, rel: &Path, args: &Value, search: bool) -> Result<Value, String> {
    let query = args
      .get("query")
      .and_then(Value::as_str)
      .unwrap_or("")
      .to_lowercase();
    if query.len() > 256 || args["content_search"] == true {
      return Err("只支持按名称搜索".into());
    }
    let recursive = args.get("recursive").and_then(Value::as_bool).unwrap_or(search);
    let limit = args
      .get("limit")
      .or_else(|| args.get("max_entries"))
      .or_else(|| args.get("max_results"))
      .and_then(Value::as_u64)
      .unwrap_or(60)
      .clamp(1, 100) as usize;
    let offset = args["offset"].as_u64().unwrap_or(0).min(MAX_ENTRIES as u64) as usize;
    let mut pending = std::collections::VecDeque::from([(rel.to_path_buf(), 0usize)]);
    let mut rows = Vec::new();
    let mut visited = 0;
    let mut truncated = false;
    let mut bytes = 0;
    'dirs: while let Some((base, depth)) = pending.pop_front() {
      let dir = match self.directory(&base) {
        Ok(d) => d,
        Err(e) if depth == 0 => return Err(e),
        Err(_) => continue,
      };
      let iter = Dir::read_from(&dir).map_err(|_| DIR_FAIL)?;
      let mut entries = Vec::new();
      for item in iter {
        if visited >= MAX_ENTRIES {
          truncated = true;
          break;
        }
        visited += 1;
        let entry = item.map_err(|_| DIR_FAIL)?;
        let Ok(name) = entry.file_name().to_str() else {
          continue;
        };
        if !visible(name) {
          continue;
        }
        let Ok(meta) = statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
          continue;
        };
        let is_dir = match FileType::from_raw_mode(meta.st_mode) {
          FileType::Directory => true,
          FileType::RegularFile if meta.st_nlink == 1 => false,
          _ => continue,
        };
        entries.push((name.to_owned(), is_dir, meta.st_size));
      }
      entries.sort_unstable();
      for (name, is_dir, size) in entries {
        let p = base.join(&name);
        if is_dir && recursive && depth < MAX_DEPTH {
          pending.push_back((p.clone(), depth + 1));
        }
        if !name.to_lowercase().contains(&query) {
          continue;
        }
        if rows.len() >= offset + limit {
          truncated = true;
          break 'dirs;
        }
        let mut row = json!({"name":name,"path":p,"is_dir":is_dir});
        if !is_dir {
          row["size_bytes"] = json!(size)
        }
        if rows.len() >= offset {
          bytes += row.to_string().len();
          if bytes > MAX_BYTES {
            truncated = true;
            break 'dirs;
          }
        }
        rows.push(row);
      }
      if visited >= MAX_ENTRIES {
        truncated = true;
        break;
      }
    }
    let rows = &rows[offset.min(rows.len())..];
    let mut out = json!({"ok":true,"path":rel,"count":rows.len(),"truncated":truncated,"offset":offset});
    out[if search { "matches" } else { "entries" }] = json!(rows);
    Ok(out)
  }

  pub fn read(&self, rel: &Path, args: &Value) -> Result<Value, String> {
    let file_name = rel
      .file_name()
      .and_then(|n| n.to_str())
      .filter(|s| visible(s))
      .ok_or(NO_ACCESS)?;
    let dir = self.directory(rel.parent().ok_or(NO_ACCESS)?)?;
    let st = statat(&dir, file_name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| NO_ACCESS)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 {
      return Err(NO_ACCESS.into());
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
    let file = File::from(openat(&dir, file_name, flags, Mode::empty()).map_err(|_| NO_ACCESS)?);
    let meta = file.metadata().map_err(|_| NO_ACCESS)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.ino() != st.st_ino || meta.dev() != st.st_dev as u64 {
      return Err(NO_ACCESS.into());
    }
    let cap = args["max_bytes"]
      .as_u64()
      .unwrap_or(MAX_BYTES as u64)
      .clamp(1, MAX_BYTES as u64) as usize;
    let offset = args
      .get("offset")
      .or_else(|| args.get("next_offset"))
      .and_then(Value::as_u64)
      .unwrap_or(0);
    if offset > meta.len() {
      return Err("读取位置超出文件末尾".into());
    }
    let mut file = file;
    file
      .seek(SeekFrom::Start(offset))
      .map_err(|_| "读取失败")?;
    let mut bytes = vec![];
    file
      .take((cap + 1) as u64)
      .read_to_end(&mut bytes)
      .map_err(|_| "读取失败")?;
    if bytes.contains(&0) {
      return Err("只支持 UTF-8 文本文件".into());
    }
    let truncated = bytes.len() > cap || offset + (bytes.len() as u64) < meta.len();
    if bytes.len() > cap {
      bytes.truncate(cap);
    }
    let text = match std::str::from_utf8(&bytes) {
      Ok(text) => text,
      Err(err) if truncated && err.error_len().is_none() => {
        std::str::from_utf8(&bytes[..err.valid_up_to()]).map_err(|_| NO_ACCESS)?
      }
      Err(_) => return Err("只支持 UTF-8 文本文件".into()),
    };
    if text.contains("PRIVATE KEY-----") {
      return Err(NO_ACCESS.into());
    }
    let mut result = json!({"ok":true,"path":rel,"content":text,"truncated":truncated,"bytes":meta.len(),"offset":offset});
    if truncated {
      result["next_offset"] = json!(offset + text.len() as u64);
    }
    Ok(result)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::{fs, os::unix::fs::symlink};
  struct Sample(PathBuf);
  impl Drop for Sample {
    fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
    }
  }
  fn fixture() -> (Sample, Folder) {
    let tmp = Sample(std::env::temp_dir().join(format!("diehao-folder-{}", uuid::Uuid::new_v4())));
    let selected = tmp.0.join("shared");
    fs::create_dir_all(selected.join("子目录")).unwrap();
    fs::write(selected.join("子目录/示例 file.txt"), "一二三\nhello").unwrap();
    fs::write(tmp.0.join("outside.txt"), "unshared").unwrap();
    let folder = Folder::open(&selected).unwrap();
    (tmp, folder)
  }
  #[test]
  fn relative_names_prefer_the_pinned_workspace_even_in_wide_mode() {
    let (tmp, folder) = fixture();
    fs::write(folder.path.join("same.txt"), "inside").unwrap();
    fs::write(tmp.0.join("same.txt"), "outside").unwrap();
    for raw in ["same.txt", "./same.txt"] {
      let target = folder.resolve(raw, true, true).unwrap();
      assert!(target.outside.is_none());
      assert_eq!(
        folder.read(&target.relative, &json!({})).unwrap()["content"],
        "inside"
      );
    }
    let outside = tmp.0.join("same.txt");
    let raw = outside.to_str().unwrap();
    assert!(folder.resolve(raw, false, true).is_err());
    let target = folder.resolve(raw, true, true).unwrap();
    let parent = Folder::open(&target.outside.unwrap()).unwrap();
    assert_eq!(
      parent.read(&target.relative, &json!({})).unwrap()["content"],
      "outside"
    );
  }

  #[test]
  fn explicit_mac_locations_are_separate_from_default_search() {
    let (_tmp, folder) = fixture();
    for path in ["", ".", "./"] {
      let target = folder.resolve(path, true, false).unwrap();
      assert!(target.outside.is_none() && target.relative.as_os_str().is_empty());
    }
    assert_eq!(
      folder.resolve("/", true, false).unwrap().outside.unwrap(),
      Path::new("/")
    );
    assert_eq!(
      folder.resolve("/tmp", true, false).unwrap().outside.unwrap(),
      Path::new("/private/tmp")
    );
    let user = std::env::var_os("HOME").unwrap();
    let target = folder.resolve("~/Documents/demo.txt", true, true).unwrap();
    assert_eq!(target.outside.unwrap(), PathBuf::from(user).join("Documents"));
    assert_eq!(target.relative, Path::new("demo.txt"));
    for raw in [
      "../private",
      "~/.ssh/secret",
      "/dev/null",
      "/tmp/../etc",
      "/.env",
      "~/Library/Keychains/test",
      "/tmp/.aws/credentials",
    ] {
      assert!(folder.resolve(raw, true, true).is_err(), "{raw}");
    }
  }

  #[test]
  fn outside_access_does_not_follow_links_or_change_workspace() {
    let (tmp, folder) = fixture();
    symlink(&folder.path, tmp.0.join("alias")).unwrap();
    assert!(Folder::open(&tmp.0.join("alias")).is_err());
    let outside = folder.resolve(tmp.0.to_str().unwrap(), true, false).unwrap();
    let scope = Folder::open(&outside.outside.unwrap()).unwrap();
    let result = scope
      .list(&outside.relative, &json!({"query":"outside"}), true)
      .unwrap();
    assert_eq!(result["matches"][0]["name"], "outside.txt");
    assert!(folder
      .resolve("outside.txt", true, true)
      .unwrap()
      .outside
      .is_none());
    assert!(folder.read(Path::new("outside.txt"), &json!({})).is_err());
  }

  #[test]
  fn explicit_mac_paths_relative_names_and_utf8_limit() {
    let (_tmp, folder) = fixture();
    let root = folder.relative(".").unwrap();
    let entries = folder.list(&root, &json!({}), false).unwrap();
    assert_eq!(entries["entries"][0]["name"], "子目录");
    let found = folder.list(&root, &json!({"query":"FILE"}), true).unwrap();
    assert_eq!(found["matches"][0]["path"], "子目录/示例 file.txt");
    let file = folder
      .relative(folder.path.join("子目录/示例 file.txt").to_str().unwrap())
      .unwrap();
    let data = folder.read(&file, &json!({"max_bytes":7})).unwrap();
    assert_eq!(data["content"], "一二");
    assert_eq!(data["truncated"], true);
    let rest = folder
      .read(&file, &json!({"offset": data["next_offset"], "max_bytes":32}))
      .unwrap();
    assert_eq!(rest["content"], "三\nhello");
    assert_eq!(rest["truncated"], false);
  }
  #[test]
  fn no_parent_absolute_hidden_or_link_access() {
    let (tmp, folder) = fixture();
    for path in [
      "/",
      "..",
      "../outside.txt",
      "子目录/../../outside.txt",
      "/etc/passwd",
      ".ssh",
      "a/.env",
      "config.ovpn",
      "private.pem",
      "C:\\",
    ] {
      assert!(folder.relative(path).is_err(), "{path}");
    }
    let out = tmp.0.join("outside.txt");
    fs::hard_link(&out, folder.path.join("hard")).unwrap();
    symlink(&out, folder.path.join("soft")).unwrap();
    symlink(&tmp.0, folder.path.join("dirlink")).unwrap();
    for path in ["hard", "soft", "dirlink/outside.txt"] {
      assert!(folder.read(Path::new(path), &json!({})).is_err());
    }
    let listing = folder.list(Path::new(""), &json!({}), false).unwrap();
    assert_eq!(listing["count"], 1);
    assert!(folder.list(Path::new("dirlink"), &json!({}), false).is_err());
  }
  #[test]
  fn folder_handle_survives_directory_replacement_and_binary_is_rejected() {
    let (tmp, folder) = fixture();
    fs::write(folder.path.join("bad"), [0u8, 255]).unwrap();
    assert!(folder.read(Path::new("bad"), &json!({})).is_err());
    fs::rename(&folder.path, tmp.0.join("old")).unwrap();
    fs::create_dir(&folder.path).unwrap();
    fs::write(folder.path.join("new.txt"), "not granted").unwrap();
    assert!(folder.read(Path::new("new.txt"), &json!({})).is_err());
  }
  #[test]
  fn search_is_name_only_and_bounded() {
    let (_tmp, folder) = fixture();
    for i in 0..105 {
      fs::write(folder.path.join(format!("item{i:03}")), "hello").unwrap();
    }
    let root = Path::new("");
    assert!(folder.list(root, &json!({"content_search":true}), true).is_err());
    let r = folder
      .list(root, &json!({"limit":5000,"query":"item"}), true)
      .unwrap();
    assert_eq!(r["count"], 100);
    assert_eq!(r["truncated"], true);
    assert_eq!(
      folder
        .list(root, &json!({"offset":100,"query":"item"}), true)
        .unwrap()["count"],
      5
    );
  }
}
