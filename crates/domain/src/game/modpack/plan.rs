//! 安装计划组装（纯函数）与包体清单获取。

use crate::error::CoreError;
use std::path::{Path, PathBuf};

use crate::config::downloader::DownloaderConfig;
use crate::game::community::curseforge_files;
use crate::game::loader::LoaderChoice;
use crate::game::version::manifest::fetch_version_list;
use crate::util::open_zip;
use crate::util::safe_relative_path;
use crate::util::{
    config_dir, fnv1a64, is_simple_name, modified_secs, sanitize_fs_name, unique_child_dir,
};

use super::curseforge::{direct_pack_file, parse_curseforge_manifest, resolve_cf_files};
use super::detect::{detect_pack, existing_overrides};
use super::directory::parse_directory_pack;
use super::hmcl::parse_hmcl_pack;
use super::mcbbs::parse_mcbbs_pack;
use super::model::{
    ModpackRequest, ModpackTarget, OverridesRef, PackFile, PackKind, PackMetaInfo, PackPlan,
    PackSource,
};
use super::modrinth::parse_modrinth_index;
use super::multimc::parse_mmc_pack;

/// 内嵌整合包上限（PCL 带启动器包可能含完整游戏目录）。
const MAX_EMBEDDED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// 包体缓存目录（在线包、内嵌包与恢复计划共用）。
pub(crate) fn cache_dir() -> PathBuf {
    config_dir().join("modpacks")
}

/// 同 `cache_key` 的既有整合包目录名（多份取最新）；宿主安装后据此定位实例。
pub fn find_pack_dir(mc: &Path, cache_key: &str) -> Option<String> {
    find_reusable_pack_dir(mc, cache_key).map(|(dir_name, _)| dir_name)
}

/// 同 cache_key 的既有整合包目录与其身份标记；多份（用户曾选“新建实例”）取最新目录。
fn find_reusable_pack_dir(mc: &Path, cache_key: &str) -> Option<(String, serde_json::Value)> {
    let entries = std::fs::read_dir(mc.join("versions")).ok()?;
    let mut best: Option<(std::time::SystemTime, String, serde_json::Value)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(dir.join("elytra-pack.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if v["cache_key"].as_str() != Some(cache_key) {
            continue;
        }
        let mtime = std::fs::metadata(&dir)
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best
            .as_ref()
            .is_none_or(|(best_mtime, ..)| mtime > *best_mtime)
        {
            best = Some((mtime, dir.file_name()?.to_string_lossy().to_string(), v));
        }
    }
    best.map(|(_, dir_name, marker)| (dir_name, marker))
}

/// 复用目录改名：仅当目录名仍是上次启动器写入的名字（标记 `dir_name`）时改名，保留用户手动重命名。
fn reconcile_reused_dir(
    versions: &Path,
    old: &str,
    marker: &serde_json::Value,
    desired_base: &str,
    legacy_default: &str,
) -> String {
    if old == desired_base {
        return old.to_string();
    }
    let managed = marker["dir_name"]
        .as_str()
        .map(|name| name == old)
        // v0.1.x 标记无 dir_name：旧版默认命名 `{包名}-{mc}` 视为启动器管理。
        .unwrap_or_else(|| old == legacy_default);
    if !managed {
        return old.to_string();
    }
    let target = unique_child_dir(versions, desired_base);
    match std::fs::rename(versions.join(old), versions.join(&target)) {
        Ok(()) => target,
        Err(_) => old.to_string(),
    }
}

/// 包身份缓存键：`{净化包名}-{来源哈希8}`（包体缓存 / 计划文件 / 版本身份标记共用）。
pub fn cache_key(request: &ModpackRequest) -> String {
    let seed = match &request.source {
        PackSource::Local { path } => path.clone(),
        PackSource::Online { url, .. } => url.clone(),
    };
    format!(
        "{}-{:08x}",
        sanitize_fs_name(&request.name, "modpack"),
        fnv1a64(&seed)
    )
}

pub struct PackMeta<'a> {
    pub pack_name: &'a str,
    pub cache_key: &'a str,
    pub mc_version: &'a str,
    pub loader: Option<LoaderChoice>,
    pub optifine: Option<String>,
    pub files: Vec<PackFile>,
    pub restricted: Vec<String>,
    pub overrides: Vec<OverridesRef>,
    pub version_url: String,
    pub minecraft_dir: &'a Path,
    pub kind: PackKind,
    pub meta: PackMetaInfo,
}

/// 组装 PackPlan（纯函数，无网络）：非空校验、路径穿越防护、`{净化包名}-{mc}` 命名与 `_{n}` 冲突消解；overrides 由格式解析器提供。
pub fn assemble_plan(meta: PackMeta<'_>) -> Result<PackPlan, CoreError> {
    assemble_plan_target(meta, None, &ModpackTarget::Auto)
}

/// 同 [`assemble_plan`]，但允许宿主指定实例目录名（本地导入传包内清单名）。
pub fn assemble_plan_named(
    meta: PackMeta<'_>,
    preferred_dir_name: Option<&str>,
) -> Result<PackPlan, CoreError> {
    assemble_plan_target(meta, preferred_dir_name, &ModpackTarget::Auto)
}

/// 同 [`assemble_plan_named`]，并按用户选择处理同源复用 / 指定实例 / 强制新建。
pub fn assemble_plan_target(
    meta: PackMeta<'_>,
    preferred_dir_name: Option<&str>,
    target: &ModpackTarget,
) -> Result<PackPlan, CoreError> {
    let PackMeta {
        pack_name,
        cache_key,
        mc_version,
        loader,
        optifine,
        files,
        restricted,
        overrides,
        version_url,
        minecraft_dir,
        kind,
        meta,
    } = meta;
    let mc_version = mc_version.trim().to_string();

    if files.is_empty() && overrides.is_empty() && restricted.is_empty() {
        return Err(err_keyed!(
            "errors.modpack.emptyContent",
            "整合包没有可安装的内容（无文件且无覆盖）"
        ));
    }
    // 路径穿越防护提前到计划期：坏条目解析期即报错，不带病安装
    for f in &files {
        safe_relative_path(&f.path)?;
    }
    // 覆盖前缀来自外部清单（CF 自定义目录 / MMC 包装目录），同样必须在计划期校验
    for ov in &overrides {
        let rel = ov.prefix.trim_end_matches('/');
        if rel.is_empty() || safe_relative_path(rel).is_err() {
            return Err(err_keyed!(
                "errors.modpack.badOverridesDir",
                "整合包覆盖目录名无效\n{rel}"
            ));
        }
        for skip in &ov.skip {
            let skip_rel = skip.trim_end_matches('/');
            if skip_rel.is_empty() || safe_relative_path(skip_rel).is_err() {
                return Err(err_keyed!(
                    "errors.modpack.badOverridesDir",
                    "整合包覆盖目录名无效\n{skip}"
                ));
            }
        }
    }

    // 包名净化统一走 util（Windows 保留名回退 "modpack"）；本地导入优先用包内清单名。
    let base_dir = match preferred_dir_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => sanitize_fs_name(name, "modpack"),
        None => format!("{}-{}", sanitize_fs_name(pack_name, "modpack"), mc_version),
    };
    let versions_dir = minecraft_dir.join("versions");
    let legacy_default = format!("{}-{}", sanitize_fs_name(pack_name, "modpack"), mc_version);
    let version_dir_name = match target {
        ModpackTarget::Existing { dir_name }
            if is_simple_name(dir_name) && versions_dir.join(dir_name).is_dir() =>
        {
            dir_name.clone()
        }
        ModpackTarget::New => unique_child_dir(&versions_dir, &base_dir),
        // Auto 或无效的 Existing：同 cache_key 复用（必要时更新实例名），否则新建。
        _ => match find_reusable_pack_dir(minecraft_dir, cache_key) {
            Some((old, marker)) => {
                reconcile_reused_dir(&versions_dir, &old, &marker, &base_dir, &legacy_default)
            }
            None => unique_child_dir(&versions_dir, &base_dir),
        },
    };

    Ok(PackPlan {
        name: pack_name.to_string(),
        cache_key: cache_key.to_string(),
        mc_version,
        loader,
        optifine,
        version_url,
        version_dir_name,
        files,
        restricted,
        overrides,
        kind: Some(kind),
        meta: Some(meta),
    })
}

/// 本地导入的实例目录名：包内清单 name（附归一化版本）→ 标准名 `{mc}-{loader}-{ver}` → 压缩包文件名。
fn preferred_local_dir_name(
    request: &ModpackRequest,
    meta: &PackMetaInfo,
    mc_version: &str,
    loader: Option<&LoaderChoice>,
    optifine: Option<&str>,
) -> Option<String> {
    let PackSource::Local { path } = &request.source else {
        return None;
    };
    normalized_display_name(&meta.name, &meta.version)
        .or_else(|| {
            let identity = pack_identity(mc_version, loader, optifine);
            (!identity.is_empty()).then_some(identity)
        })
        .or_else(|| {
            Path::new(path)
                .file_name()
                .map(|name| sanitize_fs_name(&name.to_string_lossy(), "modpack"))
        })
}

/// 商业包展示名归一化：净化文件名字符；version 去掉前导 `v`，包名已含版本时不重复拼接。
pub fn normalized_display_name(name: &str, version: &str) -> Option<String> {
    let raw = name.trim();
    if raw.is_empty() {
        return None;
    }
    let name = sanitize_fs_name(raw, "modpack");
    let version = normalize_pack_version(version);
    if version.is_empty() || name.to_lowercase().contains(&version.to_lowercase()) {
        return Some(name);
    }
    Some(format!("{name}-{version}"))
}

fn normalize_pack_version(version: &str) -> String {
    let version = version.trim();
    let version = version
        .strip_prefix('v')
        .or_else(|| version.strip_prefix('V'))
        .unwrap_or(version);
    version.trim().to_string()
}

/// 启动器识别的标准实例名：`{mc}-{loader}-{loaderVersion}`（无 loader 为 `{mc}`，OptiFine 单独标记）。
pub fn pack_identity(
    mc_version: &str,
    loader: Option<&LoaderChoice>,
    optifine: Option<&str>,
) -> String {
    pack_identity_from_parts(
        mc_version,
        loader.map(|choice| choice.kind.name()),
        loader.map(|choice| choice.version.as_str()),
        optifine,
    )
}

/// 字符串形态的 [`pack_identity`]：供宿主直接用 `resolve_version_meta` 的返回值匹配本地实例；
/// loader 版本未知时省略尾段（`{mc}-{loader}`），不写空版本号。
pub fn pack_identity_from_parts(
    mc_version: &str,
    loader: Option<&str>,
    loader_version: Option<&str>,
    optifine: Option<&str>,
) -> String {
    let mc = mc_version.trim();
    if let Some(loader) = loader.filter(|value| !value.trim().is_empty()) {
        return match loader_version
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(version) => format!("{mc}-{loader}-{version}"),
            None => format!("{mc}-{loader}"),
        };
    }
    if let Some(optifine) = optifine.filter(|value| !value.trim().is_empty()) {
        return format!("{mc}-optifine-{}", optifine.trim());
    }
    mc.to_string()
}

/// 本地导入前的只读检查结果：用于和本地实例匹配并让用户选择更新/新建。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PackInspection {
    /// 清单原始包名
    pub name: String,
    /// 清单原始包版本
    pub version: String,
    pub mc_version: String,
    pub loader: Option<LoaderChoice>,
    pub optifine: Option<String>,
    /// 归一化后的实例名（商业包名 + 版本，或标准名/文件名兜底）
    pub display_name: String,
    /// 标准身份 `{mc}-{loader}-{loaderVersion}`，用于和本地实例匹配
    pub identity: String,
}

/// 只读解析整合包（不联网）：清单 JSON + 包内实例 JSON/JAR → 包名、MC、loader 与标准身份。
pub fn inspect_pack(
    zip_path: &Path,
    request: &ModpackRequest,
) -> Result<PackInspection, CoreError> {
    inspect_pack_depth(zip_path, request, 0)
}

fn inspect_pack_depth(
    zip_path: &Path,
    request: &ModpackRequest,
    depth: usize,
) -> Result<PackInspection, CoreError> {
    if depth > 2 {
        bail_key!(
            "errors.modpack.embeddedTooDeep",
            "整合包嵌套层数过多\n最多支持两层内嵌包"
        );
    }
    let mut archive = open_zip(zip_path, "整合包")?;
    let detected = detect_pack(&mut archive)?;
    drop(archive);
    if let Some(member) = detected.embedded.as_deref() {
        let inner = extract_embedded(zip_path, member, request)?;
        return inspect_pack_depth(&inner, request, depth + 1);
    }
    let zip_text = zip_path.display().to_string();
    let (mc_version, loader, optifine, meta) = match detected.kind {
        PackKind::Modrinth => {
            let parsed = parse_modrinth_index(&detected.manifest)?;
            (parsed.mc_version, parsed.loader, None, parsed.meta)
        }
        PackKind::CurseForge => {
            let parsed = parse_curseforge_manifest(&detected.manifest)?;
            (parsed.mc_version, parsed.loader, None, parsed.meta)
        }
        PackKind::MultiMc => {
            let parsed = parse_mmc_pack(&detected, &zip_text)?;
            (
                parsed.mc_version,
                parsed.loader,
                parsed.optifine,
                parsed.meta,
            )
        }
        PackKind::Directory => {
            let parsed = parse_directory_pack(&detected, &zip_text)?;
            (parsed.mc_version, parsed.loader, None, parsed.meta)
        }
        PackKind::Hmcl => {
            let parsed = parse_hmcl_pack(&detected, &zip_text)?;
            (parsed.mc_version, parsed.loader, None, parsed.meta)
        }
        PackKind::Mcbbs => {
            let parsed = parse_mcbbs_pack(&detected, &zip_text)?;
            (
                parsed.mc_version,
                parsed.loader,
                parsed.optifine,
                parsed.meta,
            )
        }
        PackKind::PclLauncher => {
            bail_key!(
                "errors.modpack.embeddedMissing",
                "带启动器整合包缺少内嵌整合包"
            );
        }
    };
    let identity = pack_identity(&mc_version, loader.as_ref(), optifine.as_deref());
    let display_name = normalized_display_name(&meta.name, &meta.version)
        .or_else(|| (!identity.is_empty()).then_some(identity.clone()))
        .or_else(|| match &request.source {
            PackSource::Local { path } => Path::new(path)
                .file_name()
                .map(|name| sanitize_fs_name(&name.to_string_lossy(), "modpack")),
            PackSource::Online { .. } => None,
        })
        .unwrap_or_else(|| "modpack".to_string());
    Ok(PackInspection {
        name: meta.name,
        version: meta.version,
        mc_version,
        loader,
        optifine,
        display_name,
        identity,
    })
}

/// 读包体 → 嗅探格式 → 构建 PackPlan：CF 直链优先、其余批量换链；版本 json URL 经官方清单多源回退 + TTL 缓存解析。
pub async fn build_plan(
    zip_path: &Path,
    request: &ModpackRequest,
    config: &DownloaderConfig,
) -> Result<PackPlan, CoreError> {
    build_plan_depth(zip_path, request, config, 0).await
}

async fn build_plan_depth(
    zip_path: &Path,
    request: &ModpackRequest,
    config: &DownloaderConfig,
    depth: usize,
) -> Result<PackPlan, CoreError> {
    if depth > 2 {
        bail_key!(
            "errors.modpack.embeddedTooDeep",
            "整合包嵌套层数过多\n最多支持两层内嵌包"
        );
    }
    let mut archive = open_zip(zip_path, "整合包")?;
    let detected = detect_pack(&mut archive)?;
    drop(archive);
    if let Some(member) = detected.embedded.as_deref() {
        let inner = extract_embedded(zip_path, member, request)?;
        return Box::pin(build_plan_depth(&inner, request, config, depth + 1)).await;
    }
    let zip_path_text = zip_path.display().to_string();

    let (mc_version, loader, optifine, files, restricted, overrides, meta) = match detected.kind {
        PackKind::Modrinth => {
            let parsed = parse_modrinth_index(&detected.manifest)?;
            let overrides = existing_overrides(
                &detected.members,
                &zip_path_text,
                &[
                    format!("{}overrides/", detected.base),
                    format!("{}client-overrides/", detected.base),
                ],
            );
            (
                parsed.mc_version,
                parsed.loader,
                None,
                parsed.files,
                Vec::new(),
                overrides,
                parsed.meta,
            )
        }
        PackKind::CurseForge => {
            let parsed = parse_curseforge_manifest(&detected.manifest)?;
            let mut files = Vec::new();
            let mut api_entries = Vec::new();
            for entry in &parsed.files {
                match direct_pack_file(entry) {
                    Some(file) => files.push(file),
                    None => api_entries.push(entry),
                }
            }
            let mut restricted = Vec::new();
            if !api_entries.is_empty() {
                let wanted: Vec<(i64, i64)> = api_entries
                    .iter()
                    .map(|entry| (entry.project_id, entry.file_id))
                    .collect();
                let ids: Vec<i64> = wanted.iter().map(|(_, file_id)| *file_id).collect();
                // 无 API key / 网络失败时按文件名降级为受限清单，让包内覆盖目录的物理副本仍可复用
                match curseforge_files(&ids).await {
                    Ok(data) => {
                        let (resolved, locked) = resolve_cf_files(&data, &wanted);
                        files.extend(resolved);
                        restricted.extend(locked);
                    }
                    Err(e) => return Err(e),
                }
            }
            let overrides = existing_overrides(
                &detected.members,
                &zip_path_text,
                &[format!(
                    "{}{}/",
                    detected.base,
                    parsed.overrides_dir.trim_matches('/')
                )],
            );
            (
                parsed.mc_version,
                parsed.loader,
                None,
                files,
                restricted,
                overrides,
                parsed.meta,
            )
        }
        PackKind::MultiMc => {
            let parsed = parse_mmc_pack(&detected, &zip_path_text)?;
            (
                parsed.mc_version,
                parsed.loader,
                parsed.optifine,
                Vec::new(),
                Vec::new(),
                parsed.overrides,
                parsed.meta,
            )
        }
        PackKind::Directory => {
            let parsed = parse_directory_pack(&detected, &zip_path_text)?;
            (
                parsed.mc_version,
                parsed.loader,
                None,
                Vec::new(),
                Vec::new(),
                parsed.overrides,
                parsed.meta,
            )
        }
        PackKind::Hmcl => {
            let parsed = parse_hmcl_pack(&detected, &zip_path_text)?;
            (
                parsed.mc_version,
                parsed.loader,
                None,
                Vec::new(),
                Vec::new(),
                parsed.overrides,
                parsed.meta,
            )
        }
        PackKind::Mcbbs => {
            let parsed = parse_mcbbs_pack(&detected, &zip_path_text)?;
            let mut files = parsed.files;
            let mut restricted = Vec::new();
            if !parsed.curse.is_empty() {
                let wanted: Vec<(i64, i64)> = parsed
                    .curse
                    .iter()
                    .map(|file| (file.project_id, file.file_id))
                    .collect();
                let ids: Vec<i64> = wanted.iter().map(|(_, file_id)| *file_id).collect();
                match curseforge_files(&ids).await {
                    Ok(data) => {
                        let (resolved, locked) = resolve_cf_files(&data, &wanted);
                        files.extend(resolved);
                        restricted.extend(locked);
                    }
                    Err(_) => {
                        for file in &parsed.curse {
                            restricted.push(
                                file.file_name
                                    .clone()
                                    .unwrap_or_else(|| format!("fileID {}", file.file_id)),
                            );
                        }
                    }
                }
            }
            (
                parsed.mc_version,
                parsed.loader,
                parsed.optifine,
                files,
                restricted,
                parsed.overrides,
                parsed.meta,
            )
        }
        PackKind::PclLauncher => {
            bail_key!(
                "errors.modpack.embeddedMissing",
                "带启动器整合包缺少内嵌整合包"
            );
        }
    };

    // 本地导入优先用包内清单名（导出包即原实例名；完整目录包为版本 JSON id），
    // 读不到再退回标准名/压缩包文件名；在线包仍用 `{包名}-{mc}`。
    let preferred_dir_name = preferred_local_dir_name(
        request,
        &meta,
        &mc_version,
        loader.as_ref(),
        optifine.as_deref(),
    );

    let manifest = fetch_version_list(config).await?;
    let trimmed = mc_version.trim();
    let version_url = manifest
        .versions
        .iter()
        .find(|v| v.id == trimmed)
        .map(|v| v.url.clone())
        .ok_or_else(|| {
            keyed_msg!(
                "errors.modpack.mcVersionNotFound",
                "官方源未收录该 Minecraft 版本\n{trimmed}"
            )
        })?;

    assemble_plan_target(
        PackMeta {
            pack_name: &request.name,
            cache_key: &cache_key(request),
            mc_version: &mc_version,
            loader,
            optifine,
            files,
            restricted,
            overrides,
            version_url,
            minecraft_dir: &config.minecraft_dir_abs(),
            kind: detected.kind,
            meta,
        },
        preferred_dir_name.as_deref(),
        &request.target,
    )
}

/// PCL 带启动器包：把内嵌整合包解到缓存（不执行包内程序）；同一外层包复用已解出的副本。
pub(super) fn extract_embedded(
    outer: &Path,
    member: &str,
    request: &ModpackRequest,
) -> Result<PathBuf, CoreError> {
    let dir = cache_dir();
    std::fs::create_dir_all(&dir)
        .map_err(common_err_ctx_key!("errors.file.createDir", "创建目录失败"))?;
    // 外层文件被同名覆盖时尺寸/mtime 会变化，不能用旧内嵌包。
    let stamp = std::fs::metadata(outer)
        .map(|m| format!("{}-{}", m.len(), modified_secs(&m)))
        .unwrap_or_else(|_| "unknown".into());
    let dest = dir.join(format!("{}-embedded-{stamp}.zip", cache_key(request)));
    if dest.is_file() {
        return Ok(dest);
    }

    let mut archive = open_zip(outer, "整合包")?;
    let mut entry = archive.by_name(member).map_err(common_err_ctx_key!(
        "errors.file.read",
        "读取内嵌整合包失败"
    ))?;
    if entry.size() > MAX_EMBEDDED_BYTES {
        bail_key!(
            "errors.modpack.embeddedTooLarge",
            "内嵌整合包过大\n{member}"
        );
    }
    let tmp = dest.with_extension("zip.tmp");
    let mut out = std::fs::File::create(&tmp)
        .map_err(common_err_ctx_key!("errors.file.write", "创建文件失败"))?;
    // 中央目录的 size 可被伪造，复制时再兜一层硬上限
    let copied = std::io::copy(
        &mut std::io::Read::take(&mut entry, MAX_EMBEDDED_BYTES + 1),
        &mut out,
    )
    .map_err(common_err_ctx_key!("errors.file.write", "写入文件失败"))?;
    drop(out);
    if copied > MAX_EMBEDDED_BYTES {
        std::fs::remove_file(&tmp).ok();
        bail_key!(
            "errors.modpack.embeddedTooLarge",
            "内嵌整合包过大\n{member}"
        );
    }
    std::fs::rename(&tmp, &dest)
        .map_err(common_err_ctx_key!("errors.file.write", "写入文件失败"))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::loader::{LoaderChoice, LoaderKind};

    fn local(path: &str) -> ModpackRequest {
        ModpackRequest {
            name: "file-stem".into(),
            icon_url: None,
            source: PackSource::Local { path: path.into() },
            target: ModpackTarget::Auto,
        }
    }

    fn meta<'a>(cache_key: &'a str, minecraft_dir: &'a Path) -> PackMeta<'a> {
        PackMeta {
            pack_name: "Pack",
            cache_key,
            mc_version: "1.21.1",
            loader: None,
            optifine: None,
            files: vec![PackFile {
                path: "mods/a.jar".into(),
                url: "u".into(),
                sha1: String::new(),
                size: 0,
            }],
            restricted: Vec::new(),
            overrides: Vec::new(),
            version_url: "u".into(),
            minecraft_dir,
            kind: PackKind::Modrinth,
            meta: PackMetaInfo::default(),
        }
    }

    #[test]
    fn target_auto_renames_managed_dir_but_keeps_manual_name() {
        let mc = tempfile::tempdir().unwrap();
        let versions = mc.path().join("versions");
        let managed = versions.join("Pack-1.0");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            managed.join("elytra-pack.json"),
            r#"{"cache_key":"k","dir_name":"Pack-1.0"}"#,
        )
        .unwrap();
        let plan =
            assemble_plan_target(meta("k", mc.path()), Some("Pack-2.0"), &ModpackTarget::Auto)
                .unwrap();
        assert_eq!(plan.version_dir_name, "Pack-2.0");
        assert!(versions.join("Pack-2.0").is_dir());
        assert!(!managed.exists(), "启动器管理的目录应随版本改名");

        let manual = versions.join("MyPack");
        std::fs::create_dir_all(&manual).unwrap();
        std::fs::write(
            manual.join("elytra-pack.json"),
            r#"{"cache_key":"k2","dir_name":"Pack-1.0"}"#,
        )
        .unwrap();
        let plan = assemble_plan_target(
            meta("k2", mc.path()),
            Some("Pack-3.0"),
            &ModpackTarget::Auto,
        )
        .unwrap();
        assert_eq!(plan.version_dir_name, "MyPack", "用户手动改名不应被覆盖");

        let legacy = versions.join("Pack-1.21.1");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("elytra-pack.json"), r#"{"cache_key":"k3"}"#).unwrap();
        let plan = assemble_plan_target(
            meta("k3", mc.path()),
            Some("Pack-4.0"),
            &ModpackTarget::Auto,
        )
        .unwrap();
        assert_eq!(plan.version_dir_name, "Pack-4.0");
        assert!(!legacy.exists(), "旧版默认命名在升级后应随包名更新");
    }

    #[test]
    fn target_new_ignores_reusable_dir_and_suffixes_conflict() {
        let mc = tempfile::tempdir().unwrap();
        let versions = mc.path().join("versions");
        let old = versions.join("Pack-1.0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("elytra-pack.json"), r#"{"cache_key":"k"}"#).unwrap();
        std::fs::create_dir_all(versions.join("Pack-2.0")).unwrap();

        let plan =
            assemble_plan_target(meta("k", mc.path()), Some("Pack-2.0"), &ModpackTarget::New)
                .unwrap();
        assert_eq!(plan.version_dir_name, "Pack-2.0_1");
        assert!(old.is_dir(), "新建实例不得复用/移动旧目录");
    }

    #[test]
    fn target_existing_reuses_selected_dir() {
        let mc = tempfile::tempdir().unwrap();
        let selected = mc.path().join("versions").join("Chosen");
        std::fs::create_dir_all(&selected).unwrap();
        let target = ModpackTarget::Existing {
            dir_name: "Chosen".into(),
        };
        let plan = assemble_plan_target(meta("k", mc.path()), Some("Other"), &target).unwrap();
        assert_eq!(plan.version_dir_name, "Chosen");
    }

    #[test]
    fn local_dir_name_normalizes_commercial_name_and_falls_back() {
        let meta = PackMetaInfo {
            name: "Foo".into(),
            version: "v1.2.3".into(),
            author: String::new(),
        };
        assert_eq!(
            preferred_local_dir_name(
                &local("packs/26.3-fabric-0.20.1.mrpack"),
                &meta,
                "",
                None,
                None
            ),
            Some("Foo-1.2.3".into()),
            "商业包名附归一化版本（去前导 v）"
        );

        let standard = PackMetaInfo {
            name: "26.3-fabric-0.20.1".into(),
            version: "26.3-fabric-0.20.1".into(),
            author: String::new(),
        };
        assert_eq!(
            preferred_local_dir_name(
                &local("packs/26.3-fabric-0.20.1.mrpack"),
                &standard,
                "26.3",
                None,
                None
            ),
            Some("26.3-fabric-0.20.1".into()),
            "包名已含版本时不重复拼接"
        );

        let empty = PackMetaInfo::default();
        assert_eq!(
            preferred_local_dir_name(
                &local("packs/26.3-fabric-0.20.1.mrpack"),
                &empty,
                "",
                None,
                None
            ),
            Some("26.3-fabric-0.20.1.mrpack".into()),
            "清单为空时退回压缩包文件名"
        );

        let loader = LoaderChoice {
            kind: LoaderKind::Fabric,
            version: "0.20.1".into(),
        };
        assert_eq!(
            preferred_local_dir_name(
                &local("packs/pack.mrpack"),
                &empty,
                "26.3",
                Some(&loader),
                None
            ),
            Some("26.3-fabric-0.20.1".into()),
            "无清单名时用启动器标准身份"
        );

        let online = ModpackRequest {
            name: "online".into(),
            icon_url: None,
            source: PackSource::Online {
                url: "https://x/a.mrpack".into(),
                sha1: String::new(),
                size: 0,
            },
            target: ModpackTarget::Auto,
        };
        assert_eq!(
            preferred_local_dir_name(&online, &empty, "", None, None),
            None,
            "在线包保持 包名-mc 命名"
        );
    }

    #[test]
    fn pack_identity_from_parts_handles_missing_loader_version() {
        assert_eq!(
            pack_identity_from_parts("1.21.1", Some("fabric"), Some("0.16.9"), None),
            "1.21.1-fabric-0.16.9"
        );
        assert_eq!(
            pack_identity_from_parts("1.21.1", Some("fabric"), None, None),
            "1.21.1-fabric",
            "未知 loader 版本时省略尾段"
        );
        assert_eq!(
            pack_identity_from_parts("1.21.1", None, None, Some("HD_U_I6")),
            "1.21.1-optifine-HD_U_I6"
        );
        assert_eq!(
            pack_identity_from_parts("1.21.1", None, None, None),
            "1.21.1"
        );
    }
}
