//! 构建期资源嵌入：给 Windows 可执行文件补上应用图标与版本信息。
//!
//! 设计原理（Why）：
//! - Windows 的图标与文件版本属于 PE 资源，只能在链接期由 `.res` 提供；
//!   cargo-packager 只负责安装器自身与快捷方式，不会改动被安装的 exe。缺了这一步，
//!   资源管理器、任务栏、开始菜单、Alt+Tab 与任务管理器看到的都是系统默认图标。
//! - `.rc` 现场生成而不是手写：版本号直接取 `CARGO_PKG_VERSION`（workspace 版本），
//!   发版时不会漏改死写的数字；图标路径写成绝对路径并统一用 `/` 分隔，绕开 rc.exe
//!   按当前工作目录解析相对路径的差异。
//! - 只声明图标与 VERSIONINFO，不写 manifest：工具链已经注入默认清单，重复定义
//!   会让链接器报重复资源。
//!
//! 代价与局限：Windows 目标要求构建机具备 MSVC 资源编译器（rc.exe 或 windres），
//! 这与链接本身的前提一致，不额外增加环境要求。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// 图标资源 ID：资源管理器取 RT_GROUP_ICON 里编号最小的一组作为 exe 图标。
const ICON_RESOURCE_ID: u32 = 1;

/// 属性页展示的产品名；包名是小写的 crate 名，不适合直接当展示名。
const PRODUCT_NAME: &str = "Transom";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../packaging/icons/icon.ico");
    // 交叉编译时构建脚本跑在宿主上，必须按“目标平台”而不是宿主判断。
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_windows_resources();
    }
}

/// 生成并编译 Windows 资源脚本（图标 + VERSIONINFO）。
fn embed_windows_resources() {
    let out_dir = env_path("OUT_DIR");
    let manifest_dir = env_path("CARGO_MANIFEST_DIR");
    let icon = manifest_dir.join("../../packaging/icons/icon.ico");
    let script = version_script(&icon, &version_quadruple());

    let rc_path = out_dir.join("transom.rc");
    if let Err(error) = std::fs::write(&rc_path, script) {
        panic!(
            "写入 Windows 资源脚本失败，路径: {}，原因: {error}",
            rc_path.display()
        );
    }
    // 图标属于"有则更好"的资源：资源编译器缺失或失败时只告警，不拦住整个构建，
    // 否则在没有 Windows SDK 的机器上连 mac/linux 的 CI 都会被这行拖垮。
    if let Err(result) = embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional()
    {
        println!("cargo:warning=Windows 资源嵌入失败，exe 图标与版本信息将缺失: {result}");
    }
}

/// 读取 Cargo 注入的构建期路径。
///
/// 这里直接 panic：两个变量由 Cargo 保证存在，缺失只可能是构建方式被破坏，
/// 应当立刻失败而不是静默产出没有图标的二进制。
fn env_path(key: &str) -> PathBuf {
    PathBuf::from(
        std::env::var_os(key)
            .unwrap_or_else(|| panic!("构建期缺少环境变量 {key}，无法生成 Windows 资源")),
    )
}

/// 把 `CARGO_PKG_VERSION` 转成 VERSIONINFO 要求的四段数字。
fn version_quadruple() -> [u32; 4] {
    let raw = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut parts = [0_u32; 4];
    for (slot, text) in parts.iter_mut().zip(raw.split(['.', '-', '+'])) {
        // 预发布后缀（如 1.11.2-rc.1）解析失败时按 0 处理，不让版本号挡住打包。
        *slot = text.parse().unwrap_or(0);
    }
    parts
}

/// 拼出 `.rc` 文本：一个图标组加一段文件版本信息。
fn version_script(icon: &Path, version: &[u32; 4]) -> String {
    let file_version = format!(
        "{}, {}, {}, {}",
        version[0], version[1], version[2], version[3]
    );
    let dotted = format!(
        "{}.{}.{}.{}",
        version[0], version[1], version[2], version[3]
    );
    let description = std::env::var("CARGO_PKG_DESCRIPTION").unwrap_or_default();
    let package = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    let copyright = std::env::var("CARGO_PKG_LICENSE").unwrap_or_default();

    let mut script = String::with_capacity(1024);
    writeln!(
        script,
        "{} ICON \"{}\"",
        ICON_RESOURCE_ID,
        escape_path(icon)
    )
    .expect("写入内存字符串不会失败");
    writeln!(script, "{} VERSIONINFO", ICON_RESOURCE_ID).expect("写入内存字符串不会失败");
    writeln!(script, "FILEVERSION {file_version}").expect("写入内存字符串不会失败");
    writeln!(script, "PRODUCTVERSION {file_version}").expect("写入内存字符串不会失败");
    writeln!(script, "FILEOS 0x40004L").expect("写入内存字符串不会失败");
    writeln!(script, "FILETYPE 0x1L").expect("写入内存字符串不会失败");
    writeln!(script, "BEGIN").expect("写入内存字符串不会失败");
    writeln!(script, "  BLOCK \"StringFileInfo\"").expect("写入内存字符串不会失败");
    writeln!(script, "  BEGIN").expect("写入内存字符串不会失败");
    // 040904B0：英文（0x0409）+ Unicode（0x04B0），与下面的 Translation 逐字对应。
    writeln!(script, "    BLOCK \"040904B0\"").expect("写入内存字符串不会失败");
    writeln!(script, "    BEGIN").expect("写入内存字符串不会失败");
    for (key, value) in [
        ("FileDescription", description.as_str()),
        ("FileVersion", dotted.as_str()),
        ("InternalName", package.as_str()),
        ("OriginalFilename", "transom.exe"),
        ("ProductName", PRODUCT_NAME),
        ("ProductVersion", dotted.as_str()),
        ("LegalCopyright", copyright.as_str()),
    ] {
        writeln!(
            script,
            "      VALUE \"{key}\", \"{}\"",
            escape_string(value)
        )
        .expect("写入内存字符串不会失败");
    }
    writeln!(script, "    END").expect("写入内存字符串不会失败");
    writeln!(script, "  END").expect("写入内存字符串不会失败");
    writeln!(script, "  BLOCK \"VarFileInfo\"").expect("写入内存字符串不会失败");
    writeln!(script, "  BEGIN").expect("写入内存字符串不会失败");
    writeln!(script, "    VALUE \"Translation\", 0x409, 1200").expect("写入内存字符串不会失败");
    writeln!(script, "  END").expect("写入内存字符串不会失败");
    writeln!(script, "END").expect("写入内存字符串不会失败");
    script
}

/// 路径写进 `.rc` 时统一成正斜杠：rc.exe 接受正斜杠，反斜杠会被当成转义符。
fn escape_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 字符串型 VALUE 只把双引号与反斜杠转义，避免描述文本破坏 rc 语法。
fn escape_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}
