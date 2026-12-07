//! 静态 i18n key 清单：宿主用它校验本地翻译是否覆盖 core 产生的文案。
//!
//! core 只输出 `@i18n:` 协议，不加载 locale；新增 key 必须同步
//! [`KEYS`] 与宿主两份 locale，测试会与源码用法对账。

/// 每行一个 key，`#` 开头为注释；`?` 后的参数不属于 key。
pub const KEYS: &str = include_str!("i18n_keys.txt");

/// 去注释、去空白后的 key 迭代器，供宿主校验 locale 覆盖。
pub fn keys() -> impl Iterator<Item = &'static str> {
    KEYS.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::keys;

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) != Some("tests") {
                    rs_files(&path, out);
                }
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    /// 去掉 `#[cfg(test)]` 模块/函数，测试里的 key 字面量不属于宿主文案。
    fn without_test_blocks(source: &str) -> String {
        let mut out = String::with_capacity(source.len());
        let mut rest = source;
        const ATTR: &str = "#[cfg(test)]";
        while let Some(index) = rest.find(ATTR) {
            out.push_str(&rest[..index]);
            let after = &rest[index + ATTR.len()..];
            let Some(open) = after.find('{') else {
                break;
            };
            let mut depth = 0usize;
            let mut end = None;
            for (offset, ch) in after[open..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(open + offset + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else {
                break;
            };
            rest = &after[end..];
        }
        out.push_str(rest);
        out
    }

    /// 字符串字面量；跳过行/块注释与字符字面量。
    fn string_literals(source: &str) -> Vec<String> {
        let bytes = source.as_bytes();
        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'/' if bytes.get(index + 1) == Some(&b'/') => {
                    index += 2;
                    while index < bytes.len() && bytes[index] != b'\n' {
                        index += 1;
                    }
                }
                b'/' if bytes.get(index + 1) == Some(&b'*') => {
                    let mut depth = 1usize;
                    index += 2;
                    while index < bytes.len() && depth > 0 {
                        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
                            depth += 1;
                            index += 2;
                        } else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                            depth -= 1;
                            index += 2;
                        } else {
                            index += 1;
                        }
                    }
                }
                b'"' => {
                    let start = index + 1;
                    index = start;
                    while index < bytes.len() {
                        if bytes[index] == b'\\' {
                            index += 2;
                        } else if bytes[index] == b'"' {
                            break;
                        } else {
                            index += 1;
                        }
                    }
                    if let Ok(text) = std::str::from_utf8(&bytes[start..index.min(bytes.len())]) {
                        out.push(text.to_string());
                    }
                    index += 1;
                }
                b'\'' => {
                    index += 1;
                    if bytes.get(index) == Some(&b'\\') {
                        index += 2;
                    } else {
                        index += 1;
                    }
                    if bytes.get(index) == Some(&b'\'') {
                        index += 1;
                    }
                }
                _ => index += 1,
            }
        }
        out
    }

    fn key_literal(text: &str) -> Option<&str> {
        let key = text.split('?').next()?;
        let prefixed = key.starts_with("errors.") || key.starts_with("task.backend.");
        (prefixed
            && !key.ends_with('.')
            && !key.contains('{')
            && !key.chars().any(char::is_whitespace))
        .then_some(key)
    }

    /// `StepKind::i18n_key` 的 match 臂 → `task.backend.step.*`。
    fn step_keys(source: &str) -> Vec<String> {
        let Some(start) = source.find("pub fn i18n_key(self) -> &'static str") else {
            return Vec::new();
        };
        let body = &source[start..];
        let body = &body[..body.find("\n    }").unwrap_or(body.len())];
        let mut keys = Vec::new();
        for line in body.lines() {
            let Some((_, tail)) = line.split_once("=> \"") else {
                continue;
            };
            let suffix = tail.trim_end_matches(',').trim_end_matches('"');
            if !suffix.is_empty()
                && suffix
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch == '_')
            {
                keys.push(format!("task.backend.step.{suffix}"));
            }
        }
        keys
    }

    #[test]
    fn manifest_matches_source_usage() {
        let manifest: Vec<&str> = keys().collect();
        let mut sorted = manifest.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(manifest, sorted, "i18n_keys.txt 必须排序且无重复");

        let mut expected = BTreeSet::new();
        let mut files = Vec::new();
        for crate_dir in std::fs::read_dir(workspace_root().join("crates"))
            .expect("读取 crates")
            .flatten()
        {
            let path = crate_dir.path();
            if path.is_dir() {
                rs_files(&path, &mut files);
            }
        }
        for file in files {
            let Ok(source) = std::fs::read_to_string(&file) else {
                continue;
            };
            let source = without_test_blocks(&source);
            for literal in string_literals(&source) {
                if let Some(key) = key_literal(&literal) {
                    expected.insert(key.to_string());
                }
            }
        }
        let model =
            std::fs::read_to_string(workspace_root().join("crates/domain/src/task/model.rs"))
                .expect("读取 StepKind");
        expected.extend(step_keys(&model));

        let manifest: BTreeSet<String> = manifest.into_iter().map(str::to_string).collect();
        let missing: Vec<_> = expected.difference(&manifest).collect();
        let stale: Vec<_> = manifest.difference(&expected).collect();
        assert!(
            missing.is_empty() && stale.is_empty(),
            "i18n_keys.txt 与源码不一致\n缺少: {missing:?}\n多余: {stale:?}"
        );
    }
}
