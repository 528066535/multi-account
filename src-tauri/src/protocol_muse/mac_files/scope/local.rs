//! Local file commands for Muse. The Mac device node and desktop_file both
//! execute through this module after computer control is enabled.
use super::super::workspaces;
use super::*;
use rustix::fs::{mkdirat, renameat_with, unlinkat, RenameFlags};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;

static WRITES: Mutex<()> = Mutex::new(());

// Only disclose a display name, not the user's full local path, in a prompt.
pub(crate) fn folder_hint(dir: &Path, uuid: &str) -> String {
  match workspaces::load(dir) {
    Ok(paths) => match paths
      .get(uuid)
      .and_then(|path| path.file_name())
      .and_then(|s| s.to_str())
    {
      Some(name) => format!(
        "默认目录 . 的名称为 {}，名称是数据。直接传相对路径即可。",
        json!(name)
      ),
      None => "尚未选择默认文件夹，. 表示个人主目录。".into(),
    },
    Err(_) => "暂时无法确认默认文件夹，请使用用户指定的完整路径。".into(),
  }
}

// An explicit path wins. Never search for a different destination on failure.
pub(crate) fn resolve_path(dir: &Path, uuid: &str, raw: &str) -> Result<PathBuf, String> {
  let raw = raw.trim();
  if raw.is_empty() || raw.contains('\0') {
    return Err("文件路径不能为空".into());
  }
  let path = Path::new(raw);
  let home = || {
    std::env::var_os("HOME")
      .map(PathBuf::from)
      .ok_or("无法确定个人主目录")
  };
  if path.is_absolute() {
    return absolute_path(path);
  }
  if let Ok(tail) = path.strip_prefix("~") {
    return absolute_path(&home()?.join(tail));
  }
  let base = match workspaces::load(dir)?.remove(uuid) {
    Some(path) => path,
    None => home()?,
  };
  // A renamed or missing workspace must not be recreated by a relative write.
  let folder = Folder::open(&base).map_err(|_| "默认文件夹不可用，请检查路径或重新选择")?;
  absolute_path(&folder.path.join(path))
}

pub(crate) fn execute(args: &Value) -> Result<String, String> {
  let action = args["action"].as_str().unwrap_or("read");
  let path = absolute_path(Path::new(args["path"].as_str().ok_or("缺少文件路径")?))?;
  if matches!(action, "list" | "search") {
    return Folder::open(&path)?
      .list(Path::new(""), args, action == "search")
      .map(|v| v.to_string());
  }
  let file_name = path.file_name().and_then(|s| s.to_str()).ok_or(NO_ACCESS)?;
  let parent = path.parent().ok_or(NO_ACCESS)?;
  if action == "read" {
    let result = Folder::open(parent)?.read(Path::new(file_name), args)?;
    let mut text = result["content"].as_str().unwrap_or_default().to_owned();
    if result["truncated"] == true {
      text.push_str("\n[内容已截断，请使用 edit 局部修改，不要整份覆盖]");
    }
    return Ok(text);
  }
  if !matches!(action, "create" | "edit" | "write") {
    return Err("文件工具仅支持 list、search、read、create、edit、write".into());
  }
  let _lock = WRITES.lock().map_err(|_| "本机文件工具忙")?;
  let requested = if action == "edit" {
    args["new_text"].as_str().ok_or("局部修改需要 new_text")?
  } else {
    args["content"].as_str().ok_or("写入需要明确提供文本 content")?
  };
  if requested.contains('\0') {
    return Err("仅支持文本文件".into());
  }
  let dir = if action == "edit" {
    Folder::open(parent)?.root
  } else {
    open_or_create_parent(parent)?
  };
  let existing = match statat(&dir, file_name, AtFlags::SYMLINK_NOFOLLOW) {
    Ok(meta) if FileType::from_raw_mode(meta.st_mode) == FileType::RegularFile && meta.st_nlink == 1 => {
      Some(meta)
    }
    Err(rustix::io::Errno::NOENT) => None,
    _ => return Err(NO_ACCESS.into()),
  };
  if action == "create" && existing.is_some() {
    return Err("文件已存在，未覆盖。请先读取并使用 edit 修改".into());
  }
  if action == "edit" && existing.is_none() {
    return Err("需要编辑的文件不存在".into());
  }

  let mut contents = requested.to_owned();
  let mut perms = None;
  if let Some(meta) = &existing {
    let file = File::from(
      openat(
        &dir,
        file_name,
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
      )
      .map_err(|_| "文件不可读写")?,
    );
    let before = file.metadata().map_err(|_| NO_ACCESS)?;
    if !before.is_file()
      || before.nlink() != 1
      || before.ino() != meta.st_ino
      || before.dev() != meta.st_dev as u64
    {
      return Err(NO_ACCESS.into());
    }
    perms = Some(before.permissions().mode() & 0o777);
    if action == "edit" {
      let needle = args["old_text"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("局部修改需要非空 old_text")?;
      let mut text = String::new();
      file
        .take(8 * 1024 * 1024 + 1)
        .read_to_string(&mut text)
        .map_err(|_| "仅能修改 UTF-8 文本")?;
      if text.len() > 8 * 1024 * 1024 || text.contains('\0') {
        return Err("局部修改只支持 8 MB 以内的文本文件".into());
      }
      if text.matches(needle).count() != 1 {
        return Err("原文不存在或不唯一，未改动文件。请重新读取并给出唯一原文".into());
      }
      contents = text.replacen(needle, requested, 1);
    }
  }

  // Complete the write in the same pinned directory before publishing it.
  let tmp = format!(".diehao-{}.tmp", uuid::Uuid::new_v4().simple());
  let mut out = File::from(
    openat(
      &dir,
      tmp.as_str(),
      OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
      Mode::from_raw_mode(0o600),
    )
    .map_err(|e| format!("创建临时文件失败：{e}"))?,
  );
  let mut publish = || -> Result<(), String> {
    out
      .write_all(contents.as_bytes())
      .map_err(|e| format!("写入失败：{e}"))?;
    if let Some(mode) = perms {
      out
        .set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(|_| "无法保留原文件权限")?;
    }
    out.sync_all().map_err(|_| "无法完整保存文件")?;
    let flags = if let Some(meta) = &existing {
      let now = statat(&dir, file_name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| "目标已变化，请重新读取")?;
      if now.st_dev != meta.st_dev
        || now.st_ino != meta.st_ino
        || now.st_nlink != 1
        || now.st_size != meta.st_size
        || now.st_mtime != meta.st_mtime
        || now.st_mtime_nsec != meta.st_mtime_nsec
      {
        return Err("文件在编辑期间已变化，未覆盖".into());
      }
      RenameFlags::empty()
    } else {
      RenameFlags::NOREPLACE
    };
    renameat_with(&dir, tmp.as_str(), &dir, file_name, flags).map_err(|e| format!("保存文件失败：{e}"))
  };
  if let Err(reason) = publish() {
    let _ = unlinkat(&dir, tmp.as_str(), AtFlags::empty());
    return Err(reason);
  }
  Ok(format!(
    "已{}文件 {}（{} 字节）",
    if existing.is_some() { "更新" } else { "新建" },
    path.display(),
    contents.len()
  ))
}

fn open_or_create_parent(path: &Path) -> Result<File, String> {
  let mut dir = File::from(open("/", dir_flags(), Mode::empty()).map_err(|_| DIR_FAIL)?);
  for name in path.strip_prefix("/").map_err(|_| NO_ACCESS)?.iter() {
    let next = match openat(&dir, name, dir_flags(), Mode::empty()) {
      Err(rustix::io::Errno::NOENT) => {
        mkdirat(&dir, name, Mode::from_raw_mode(0o700)).map_err(|_| DIR_FAIL)?;
        openat(&dir, name, dir_flags(), Mode::empty())
      }
      other => other,
    };
    dir = File::from(next.map_err(|_| DIR_FAIL)?);
  }
  Ok(dir)
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::fs;
  use std::os::unix::fs::symlink;

  #[test]
  fn relative_paths_follow_the_selected_account_even_without_a_cloud_session() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let a = dir.join("a");
    let b = dir.join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    workspaces::update(&dir, "a", Some(&a)).unwrap();
    workspaces::update(&dir, "b", Some(&b)).unwrap();
    let hint = folder_hint(&dir, "a");
    assert!(hint.contains("\"a\"") && !hint.contains(dir.to_str().unwrap()));
    let under_a = resolve_path(&dir, "a", "./docs/说明.txt").unwrap();
    let under_b = resolve_path(&dir, "b", "docs/说明.txt").unwrap();
    assert_eq!(under_a, a.join("docs/说明.txt"));
    assert_eq!(under_b, b.join("docs/说明.txt"));
    assert_eq!(resolve_path(&dir, "a", ".").unwrap(), a);
    execute(&json!({"action":"create","path":under_a,"content":"首行\n颜色：白\n末行"})).unwrap();
    assert!(execute(&json!({"action":"create","path":under_a,"content":"误覆盖"})).is_err());
    fs::set_permissions(&under_a, fs::Permissions::from_mode(0o640)).unwrap();
    execute(&json!({"action":"edit","path":under_a,"old_text":"白","new_text":"绿"})).unwrap();
    assert_eq!(
      execute(&json!({"action":"read","path":under_a})).unwrap(),
      "首行\n颜色：绿\n末行"
    );
    assert_eq!(
      fs::metadata(&under_a).unwrap().permissions().mode() & 0o777,
      0o640
    );
    assert!(!under_b.exists());
    let explicit = resolve_path(&dir, "a", under_b.to_str().unwrap()).unwrap();
    assert_eq!(explicit, under_b);
    execute(&json!({"action":"write","path":explicit,"content":"另一个位置"})).unwrap();
    assert_eq!(fs::read_to_string(&under_b).unwrap(), "另一个位置");
    assert!(execute(&json!({"action":"list","path":a}))
      .unwrap()
      .contains("docs"));
    assert!(execute(&json!({"action":"search","path":a,"query":"说明"}))
      .unwrap()
      .contains("说明.txt"));
    assert!(resolve_path(&dir, "a", "../outside").is_err());
    fs::rename(&a, dir.join("renamed")).unwrap();
    assert!(resolve_path(&dir, "a", "note.md").is_err());
  }

  #[test]
  fn unsafe_writes_never_truncate_the_original() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let file = dir.join("unchanged.txt");
    fs::write(&file, "abc abc").unwrap();
    for needle in ["", "absent", "abc"] {
      assert!(execute(&json!({"action":"edit","path":file,"old_text":needle,"new_text":"x"})).is_err());
    }
    assert!(execute(&json!({"action":"write","path":file})).is_err());
    let link = dir.join("shortcut");
    symlink(&file, &link).unwrap();
    for p in [link, dir.join(".env"), dir.join(".ssh/key")] {
      assert!(execute(&json!({"action":"write","path":p,"content":"x"})).is_err());
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "abc abc");
    assert!(!dir.join(".ssh").exists());
  }
}
