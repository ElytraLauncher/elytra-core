//! 存档世界地图：只读 region 数据，渲染 top-down / 固定 Y 切面瓦片。
//! 领域层不依赖 tauri；命令层负责版本/存档路径解析与 IPC。

#[macro_use]
extern crate elytra_domain;

pub mod chunk_pos;
pub mod folder;
mod lru_cache;
pub mod mod_color;
pub mod players;
pub mod region_io;
pub mod render;
pub mod search;
pub mod tile_cache;
pub mod world_info;

/// 清空世界预览的 region/chunk/群系/覆盖层解析缓存；退出地图页时调用。
pub fn clear_world_caches() {
    region_io::clear_caches();
    search::clear_cache();
    mod_color::clear_cache();
}

#[cfg(test)]
pub(crate) mod test_support;
