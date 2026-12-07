//! 本地目录扫描：枚举 mods（jar）/ 资源目录（zip）顶层文件与带启用态的资源条目，无网络请求。

use std::path::Path;

use serde::Serialize;

use crate::util::modified_secs;

/// 本地 mod 文件信息。
#[derive(Debug, Clone, Serialize)]
pub struct LocalModFile {
    pub file_name: String,
    /// 文件大小（字节）
    pub size: u64,
    /// 最后修改时间（unix 秒）
    pub last_modified: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum ScanFilter {
    /// 仅 .jar（mods 目录）
    Jar,
    /// 仅 .zip（材质包/数据包/光影包；文件夹形式的包不识别）
    Zip,
}

/// 版本目录下可展示的资源条目：保留启用/禁用与文件/目录形态，供列表与删除共用。
#[derive(Debug, Clone, Serialize)]
pub struct ResourceEntry {
    /// 展示名（已剥离 `.disabled` 后缀）
    pub name: String,
    pub is_dir: bool,
    pub enabled: bool,
    pub size: u64,
}

/// 扫描 `versions/{id}/{kind}`：过滤隐藏项，mods 只收 jar、saves 只收目录，
/// 其余资源目录保留文件与文件夹；按展示名大小写不敏感排序。
pub fn scan_resource_entries(version_dir: &Path, kind: &str) -> Vec<ResourceEntry> {
    let Ok(entries) = std::fs::read_dir(version_dir.join(kind)) else {
        return Vec::new();
    };
    let mods_tab = kind == "mods";
    let saves_tab = kind == "saves";
    let mut items: Vec<ResourceEntry> = entries
        .flatten()
        .filter_map(|entry| {
            let raw = entry.file_name().to_string_lossy().to_string();
            if raw.starts_with('.') {
                return None;
            }
            let (name, enabled) = match raw.strip_suffix(".disabled") {
                Some(stripped) => (stripped.to_string(), false),
                None => (raw, true),
            };
            let meta = entry.metadata().ok()?;
            if mods_tab && !name.to_ascii_lowercase().ends_with(".jar") {
                return None;
            }
            if saves_tab && !meta.is_dir() {
                return None;
            }
            Some(ResourceEntry {
                name,
                is_dir: meta.is_dir(),
                enabled,
                size: meta.len(),
            })
        })
        .collect();
    items.sort_by_key(|item| item.name.to_ascii_lowercase());
    items
}

/// 扫描目录下文件（按文件名排序，不含子目录）。
pub fn scan_dir_files(dir: &Path, filter: ScanFilter) -> Vec<LocalModFile> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let path = e.path();
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|s| s.to_str());
        let keep = match filter {
            ScanFilter::Jar => ext.is_some_and(|e| e.eq_ignore_ascii_case("jar")),
            ScanFilter::Zip => ext.is_some_and(|e| e.eq_ignore_ascii_case("zip")),
        };
        if !keep {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let meta = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        out.push(LocalModFile {
            file_name: file_name.to_string(),
            size: meta.len(),
            last_modified: modified_secs(&meta),
        });
    }
    out.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    out
}

/// 扫描 mods 目录下的 .jar（按文件名排序）。
pub fn scan_mod_files(mods_dir: &Path) -> Vec<LocalModFile> {
    scan_dir_files(mods_dir, ScanFilter::Jar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_mod_files_only_jars() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.jar"), b"a").unwrap();
        std::fs::write(dir.path().join("b.jar"), b"bb").unwrap();
        std::fs::write(dir.path().join("readme.txt"), b"readme").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("c.jar"), b"c").unwrap();

        let files = scan_mod_files(dir.path());
        let names: Vec<&str> = files.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(names, vec!["a.jar", "b.jar"]);
        assert_eq!(files[0].size, 1);
        assert_eq!(files[1].size, 2);
    }

    #[test]
    fn scan_mod_files_missing_dir_empty() {
        let dir = tempfile::tempdir().unwrap();
        let none = dir.path().join("no-such-dir");
        assert!(scan_mod_files(&none).is_empty());
    }

    #[test]
    fn scan_dir_files_zip_filter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.zip"), b"a").unwrap();
        std::fs::write(dir.path().join("b.zip"), b"bb").unwrap();
        std::fs::write(dir.path().join("c.txt"), b"c").unwrap();
        std::fs::write(dir.path().join("d.jar"), b"d").unwrap();
        std::fs::create_dir_all(dir.path().join("folder")).unwrap();
        std::fs::write(dir.path().join("folder").join("e.zip"), b"e").unwrap();

        let files = scan_dir_files(dir.path(), ScanFilter::Zip);
        let names: Vec<&str> = files.iter().map(|f| f.file_name.as_str()).collect();
        assert_eq!(names, vec!["a.zip", "b.zip"]);
        assert_eq!(files[0].size, 1);
        assert_eq!(files[1].size, 2);
    }

    #[test]
    fn scan_resource_entries_handles_disabled_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("a.jar"), b"a").unwrap();
        std::fs::write(mods.join("B.JAR.disabled"), b"b").unwrap();
        std::fs::write(mods.join("readme.txt"), b"r").unwrap();
        std::fs::create_dir_all(mods.join("folder")).unwrap();

        let items = scan_resource_entries(dir.path(), "mods");
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["a.jar", "B.JAR"], "按展示名排序且只收 jar");
        assert!(items[0].enabled);
        assert!(!items[1].enabled, "disabled 后缀应剥离并标记禁用");

        let packs = dir.path().join("resourcepacks");
        std::fs::create_dir_all(packs.join("FolderPack")).unwrap();
        std::fs::write(packs.join("pack.zip.disabled"), b"p").unwrap();
        let items = scan_resource_entries(dir.path(), "resourcepacks");
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["FolderPack", "pack.zip"]);
        assert!(items[0].is_dir);
        assert!(!items[1].enabled);

        let saves = dir.path().join("saves");
        std::fs::create_dir_all(saves.join("World")).unwrap();
        std::fs::write(saves.join("note.txt"), b"n").unwrap();
        let items = scan_resource_entries(dir.path(), "saves");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "World");
        assert!(items[0].is_dir);
    }

    #[test]
    fn scan_dir_files_extension_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("A.JAR"), b"a").unwrap();
        std::fs::write(dir.path().join("B.Zip"), b"b").unwrap();
        std::fs::write(dir.path().join("c.jar"), b"c").unwrap();
        std::fs::write(dir.path().join("d.zip"), b"d").unwrap();

        let jars: Vec<String> = scan_mod_files(dir.path())
            .into_iter()
            .map(|f| f.file_name)
            .collect();
        assert_eq!(jars, vec!["A.JAR", "c.jar"]);
        let zips: Vec<String> = scan_dir_files(dir.path(), ScanFilter::Zip)
            .into_iter()
            .map(|f| f.file_name)
            .collect();
        assert_eq!(zips, vec!["B.Zip", "d.zip"]);
    }
}
