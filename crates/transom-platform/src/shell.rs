//! 本地终端可用的 Shell 目录。
//!
//! 设计原理（Why）：设置页需要展示“系统默认、已安装 Shell、自定义路径”，而
//! 终端控制器只接受最终可执行文件与参数。把发现与去重放在平台层，UI 不必各自
//! 解析 `/etc/shells`、Windows PATH、Git for Windows 安装布局或 WSL 启动器。
//!
//! 代价与局限：目录在应用启动时快照一次；用户在进程运行期间新安装 Shell 后，
//! 需要重启 Transom 才能在选择器中出现。这样可以避免渲染路径同步扫描文件系统。

#[cfg(any(unix, windows))]
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// 一个可直接用于本地 PTY 的 Shell 选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOption {
    /// 稳定的可执行文件路径或命令名，写入设置后不再依赖显示文案。
    pub program: String,
    /// 启动 Shell 时需要附加的固定参数。
    pub args: Vec<String>,
    /// 面向用户的短名称。
    pub label: String,
    /// 是否能通过 Windows 提权 PTY 代理以管理员身份运行。
    ///
    /// WSL 启动器本身可以提权，但发行版内部仍是普通用户，因此显式标为不支持，
    /// 避免用户误以为标签内已经是 root。
    pub supports_elevation: bool,
}

/// 发现当前系统可用的 Shell。
///
/// 返回值只包含实际存在的可执行文件，并按平台习惯排序；调用方应在此基础上
/// 自行追加“系统默认”和“自定义路径”两个逻辑选项。
pub fn discover_shells() -> Vec<ShellOption> {
    #[cfg(windows)]
    {
        discover_windows_shells()
    }
    #[cfg(unix)]
    {
        discover_unix_shells()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Vec::new()
    }
}

/// 没有显式配置时使用的 Shell 程序。
pub fn system_default_program() -> String {
    #[cfg(unix)]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or_else(|| "/bin/bash".to_string())
    }
    #[cfg(windows)]
    {
        // Windows 没有 POSIX 风格的登录 Shell 环境变量；保持与旧行为一致的
        // PowerShell 默认，避免升级后所有现有用户突然落到 cmd.exe。
        "powershell.exe".to_string()
    }
    #[cfg(not(any(unix, windows)))]
    {
        "sh".to_string()
    }
}

#[cfg(unix)]
fn discover_unix_shells() -> Vec<ShellOption> {
    let mut programs = Vec::with_capacity(8);
    if let Ok(shell) = std::env::var("SHELL") {
        push_existing(&mut programs, PathBuf::from(shell));
    }
    if let Ok(contents) = std::fs::read_to_string("/etc/shells") {
        for line in contents.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            push_existing(&mut programs, PathBuf::from(line));
        }
    }
    for fallback in ["/bin/bash", "/bin/zsh", "/usr/bin/fish", "/bin/sh"] {
        push_existing(&mut programs, PathBuf::from(fallback));
    }

    let mut seen = HashSet::with_capacity(programs.len());
    let mut shells = Vec::with_capacity(programs.len());
    for program in programs {
        let key = std::fs::canonicalize(&program)
            .unwrap_or_else(|_| program.clone())
            .to_string_lossy()
            .into_owned();
        if !seen.insert(key) {
            continue;
        }
        shells.push(ShellOption {
            label: display_name(&program),
            program: program.to_string_lossy().into_owned(),
            args: Vec::new(),
            supports_elevation: false,
        });
    }
    shells
}

#[cfg(unix)]
fn push_existing(programs: &mut Vec<PathBuf>, program: PathBuf) {
    if program.is_file() && is_executable(&program) {
        programs.push(program);
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(windows)]
fn discover_windows_shells() -> Vec<ShellOption> {
    let mut candidates = Vec::with_capacity(8);

    if let Some(path) = find_in_path("pwsh.exe") {
        candidates.push(ShellOption {
            label: "PowerShell 7".to_string(),
            program: path.to_string_lossy().into_owned(),
            args: Vec::new(),
            supports_elevation: true,
        });
    }
    let powershell = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| root.join("System32/WindowsPowerShell/v1.0/powershell.exe"))
        .filter(|path| path.is_file())
        .or_else(|| find_in_path("powershell.exe"));
    if let Some(path) = powershell {
        push_windows_unique(&mut candidates, "Windows PowerShell", path, true);
    }
    let cmd = std::env::var_os("COMSPEC")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| find_in_path("cmd.exe"));
    if let Some(path) = cmd {
        push_windows_unique(&mut candidates, "Command Prompt", path, true);
    }
    let git_bashes = git_bash_candidates();
    // 只有真的装了两份及以上才需要区分；单份安装保持原有的 "Git Bash" 文案，
    // 避免给绝大多数用户凭空增加一段路径噪声。
    let disambiguate = git_bashes.len() > 1;
    for path in git_bashes {
        let label = if disambiguate {
            let location = git_bash_root_of(&path)
                .unwrap_or(&path)
                .display()
                .to_string();
            format!("Git Bash ({location})")
        } else {
            "Git Bash".to_string()
        };
        push_windows_unique(&mut candidates, &label, path, true);
    }
    for path in [find_in_path("wsl.exe"), find_in_path("wsl")]
        .into_iter()
        .flatten()
    {
        push_windows_unique(&mut candidates, "WSL", path, false);
    }
    candidates
}

/// 菜单中可用的 Git Bash 入口：每份安装一项。
///
/// 历史兼容：旧版本把 `bin\bash.exe` 与 `usr\bin\bash.exe` 都列成条目，已保存的
/// 设置可能指向后者。这些程序文件仍然存在，因此照常启动；只是选择器会把它
/// 显示成「自定义路径」，因为菜单里不再单独提供该入口。
#[cfg(windows)]
fn git_bash_candidates() -> Vec<PathBuf> {
    git_bash_entries(git_bash_roots())
}

/// 候选的 Git for Windows 安装根。
///
/// 设计原理（Why）：一份安装里同时存在 `bin\bash.exe`（MSYS 启动器，会加载
/// `/etc/profile`）与 `usr\bin\bash.exe`（bash 本体）。按可执行文件收集会让
/// 同一份安装占据多个菜单项，用户看到几个一模一样的「Git Bash」却分不出区别。
/// 因此先定位安装根，再为每个根挑选唯一入口。
#[cfg(windows)]
fn git_bash_roots() -> Vec<PathBuf> {
    let mut roots = Vec::with_capacity(9);
    if let Some(git) = find_in_path("git.exe").or_else(|| find_in_path("git"))
        && let Some(directory) = git.parent()
        && let Some(root) = find_git_root(directory)
    {
        roots.push(root.to_path_buf());
    }
    // `ProgramW6432` 覆盖 32 位进程读不到真实 64 位 Program Files 的情况；
    // `LOCALAPPDATA\Programs\Git` 是 GitHub Desktop / 用户级安装的布局。
    for variable in [
        "ProgramFiles",
        "ProgramW6432",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
    ] {
        let Some(base) = std::env::var_os(variable).map(PathBuf::from) else {
            continue;
        };
        roots.push(base.join("Git"));
        roots.push(base.join("Programs/Git"));
    }
    roots
}

/// 从 `git.exe` 所在目录向上最多三层，返回第一个具备 bash 布局的目录。
///
/// PATH 里的 `git.exe` 常见于 `<root>\cmd\`，也见过直接位于 `<root>\bin\` 或
/// `<root>\mingw64\bin\`，所以不写死层级，改为按布局特征上溯。
#[cfg(windows)]
fn find_git_root(from: &Path) -> Option<&Path> {
    let mut current = Some(from);
    for _ in 0..3 {
        let directory = current?;
        if has_git_bash_layout(directory) {
            return Some(directory);
        }
        current = directory.parent();
    }
    None
}

#[cfg(windows)]
fn has_git_bash_layout(root: &Path) -> bool {
    root.join("bin/bash.exe").is_file() || root.join("usr/bin/bash.exe").is_file()
}

/// 把候选安装根收敛为菜单条目：每个根只出一个入口，且跨来源去重。
#[cfg(windows)]
fn git_bash_entries(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for root in roots {
        let Some(entry) = git_bash_entry(&root) else {
            continue;
        };
        if seen.insert(path_key(&entry)) {
            entries.push(entry);
        }
    }
    entries
}

/// 每个安装根的唯一入口：优先 `bin\bash.exe`，它和 `git-bash.exe` 快捷方式走同
/// 一条启动路径（会加载 `/etc/profile`、做 PATH 转换）；没有才退回 `usr\bin`。
#[cfg(windows)]
fn git_bash_entry(root: &Path) -> Option<PathBuf> {
    let launcher = root.join("bin/bash.exe");
    if launcher.is_file() {
        return Some(launcher);
    }
    let native = root.join("usr/bin/bash.exe");
    native.is_file().then_some(native)
}

/// 从入口反推它所属的安装根，用于多份安装时的菜单文案。
#[cfg(windows)]
fn git_bash_root_of(entry: &Path) -> Option<&Path> {
    let directory = entry.parent()?;
    // `usr\bin\bash.exe` 比 `bin\bash.exe` 多一层，需要再上溯一次。
    let nested = directory.file_name()?.eq_ignore_ascii_case("bin")
        && directory.parent()?.file_name()?.eq_ignore_ascii_case("usr");
    if nested {
        return directory.parent()?.parent();
    }
    directory.parent()
}

/// 规范化后的小写路径，用作去重键。
///
/// 设计原理（Why）：同一份安装可能同时被 PATH、`%ProgramFiles%` 与
/// `%LOCALAPPDATA%` 命中，大小写与 8.3 短名也可能不同，直接比较原始字符串会
/// 漏判。规范化结果只用作键，不用于启动，避免 `\\?\` 前缀进入 PTY 命令行。
#[cfg(windows)]
fn path_key(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_lowercase()
}

#[cfg(windows)]
fn push_windows_unique(
    shells: &mut Vec<ShellOption>,
    label: &str,
    program: PathBuf,
    supports_elevation: bool,
) {
    let key = program.to_string_lossy().to_ascii_lowercase();
    if shells
        .iter()
        .any(|shell| shell.program.to_ascii_lowercase() == key)
    {
        return;
    }
    shells.push(ShellOption {
        program: program.to_string_lossy().into_owned(),
        args: Vec::new(),
        label: label.to_string(),
        supports_elevation,
    });
}

#[cfg(windows)]
fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    for directory in std::env::split_paths(&path) {
        let direct = directory.join(program);
        if direct.is_file() {
            return Some(direct);
        }
        if Path::new(program).extension().is_none() {
            for extension in extensions.split(';').filter(|value| !value.is_empty()) {
                let candidate = directory.join(format!("{program}{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn display_name(program: &Path) -> String {
    let name = program
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("shell");
    match name.to_ascii_lowercase().as_str() {
        "bash" => "Bash".to_string(),
        "zsh" => "Zsh".to_string(),
        "fish" => "Fish".to_string(),
        "sh" => "sh".to_string(),
        "ksh" => "Ksh".to_string(),
        "tcsh" => "Tcsh".to_string(),
        "nu" => "Nushell".to_string(),
        _ => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::discover_shells;
    #[cfg(windows)]
    use super::discover_shells;
    #[cfg(unix)]
    use super::display_name;
    #[cfg(windows)]
    use super::{
        git_bash_candidates, git_bash_entries, git_bash_entry, git_bash_root_of, path_key,
    };
    #[cfg(unix)]
    use std::path::Path;
    #[cfg(windows)]
    use std::path::{Path, PathBuf};

    #[cfg(unix)]
    #[test]
    fn known_shell_names_are_human_readable() {
        assert_eq!(display_name(Path::new("/usr/bin/zsh")), "Zsh");
        assert_eq!(display_name(Path::new("/usr/bin/pwsh.exe")), "pwsh.exe");
    }

    #[cfg(unix)]
    #[test]
    fn unix_discovery_returns_only_existing_programs() {
        let shells = discover_shells();
        assert!(!shells.is_empty(), "Unix 至少应发现 /bin/sh 或 $SHELL");
        assert!(
            shells
                .iter()
                .all(|shell| Path::new(&shell.program).is_file())
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_discovery_finds_command_prompt() {
        let shells = discover_shells();
        assert!(
            shells.iter().any(|shell| shell.label == "Command Prompt"),
            "Windows 至少应发现 cmd.exe"
        );
    }

    /// 独立的临时安装目录；同名目录先清空，避免上次残留干扰。
    #[cfg(windows)]
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("transom-shell-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// 造一份最小安装：`usr/bin/bash.exe` 必然存在，可选 MSYS 启动器。
    #[cfg(windows)]
    fn fake_git_install(root: &Path, with_launcher: bool) {
        std::fs::create_dir_all(root.join("usr/bin")).expect("创建 usr/bin");
        std::fs::write(root.join("usr/bin/bash.exe"), b"").expect("写入 bash 本体");
        if with_launcher {
            std::fs::create_dir_all(root.join("bin")).expect("创建 bin");
            std::fs::write(root.join("bin/bash.exe"), b"").expect("写入启动器");
        }
    }

    #[cfg(windows)]
    #[test]
    fn one_installation_collapses_to_single_entry() {
        let root = scratch_dir("single");
        fake_git_install(&root, true);

        // 模拟同一份安装被 PATH、%ProgramFiles% 以及直接指向子目录的多种来源命中。
        let entries = git_bash_entries(vec![
            root.clone(),
            root.join("bin"),
            root.join("usr/bin"),
            PathBuf::from(root.to_string_lossy().to_uppercase()),
        ]);

        assert_eq!(entries.len(), 1, "同一份安装只能出一个入口: {entries:?}");
        assert_eq!(entries[0], root.join("bin").join("bash.exe"));
        assert_eq!(git_bash_root_of(&entries[0]), Some(root.as_path()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn two_installations_stay_two_entries() {
        let first = scratch_dir("first");
        let second = scratch_dir("second");
        fake_git_install(&first, true);
        fake_git_install(&second, false);

        let entries = git_bash_entries(vec![first.clone(), second.clone()]);

        assert_eq!(entries.len(), 2, "两份安装应各出一个入口: {entries:?}");
        assert_eq!(git_bash_root_of(&entries[0]), Some(first.as_path()));
        assert_eq!(git_bash_root_of(&entries[1]), Some(second.as_path()));

        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[cfg(windows)]
    #[test]
    fn missing_launcher_falls_back_to_native_bash() {
        let root = scratch_dir("native");
        fake_git_install(&root, false);

        let entry = git_bash_entry(&root).expect("没有启动器时应退回 usr/bin/bash.exe");

        assert_eq!(entry, root.join("usr").join("bin").join("bash.exe"));
        assert_eq!(
            git_bash_root_of(&entry),
            Some(root.as_path()),
            "usr/bin 布局必须能反推回安装根"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 真实环境下的防回潮检查：同一份安装不会出现两次（CI 的 Windows runner
    /// 预装 Git for Windows，因此这里通常非空）。
    #[cfg(windows)]
    #[test]
    fn discovered_git_bash_entries_are_unique() {
        let entries = git_bash_candidates();
        let mut keys = std::collections::HashSet::new();
        for entry in &entries {
            let display = entry.display();
            assert!(entry.is_file(), "候选必须真实存在: {display}");
            assert!(keys.insert(path_key(entry)), "重复入口: {display}");
        }
    }
}
