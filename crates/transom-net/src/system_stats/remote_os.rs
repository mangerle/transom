//! 远端主机平台识别。
//!
//! 设计原理（Why）：`/proc`、`ss`、`systemctl` 只存在于 Linux。通过 SSH 连到
//! macOS 或 Windows 时，那套采样命令会静默失败——`2>/dev/null` 吞掉报错，
//! 分段标记照常 `echo` 出来，于是解析器读到一段"非空但没有数据"的文本，
//! 产出全 0 的指标，`parse_os_name` 再把系统名兜底成 "Linux"。
//!
//! 代价与收益：先花一次 `exec` 问 `uname -s`，就能在采样开始前分流，把
//! "平台不支持"和"占用为 0"彻底分开。

/// 远端主机所属的平台类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteOs {
    /// 具备 `/proc`、`ss`、`systemctl`，现有采样路径全部可用。
    Linux,
    /// `uname -s` 报告 `Darwin`；有 uname/df/netstat，但没有 `/proc`。
    MacOs,
    /// Windows（原生 sshd，或 Windows 上的 Git Bash / MSYS2 / Cygwin）。
    Windows,
    /// `uname` 给出了无法归类的内核名，或者根本没有 `uname`（cmd.exe）。
    Unknown,
}

impl RemoteOs {
    /// 从 `uname -s` 的标准输出判定平台。
    ///
    /// 只取第一个非空行。空输出不是"Linux 但没有名字"，而是命令根本没跑起来：
    /// POSIX 主机的 `uname` 必定有输出，Windows 的 `cmd.exe` 与 PowerShell 都
    /// 没有这个命令，报错走 stderr。
    pub fn from_uname(stdout: &str) -> Self {
        let Some(line) = stdout.lines().map(str::trim).find(|line| !line.is_empty()) else {
            return Self::Unknown;
        };
        // 内核名是固定字面量，不做大小写折叠，避免把别的输出误判成 Linux。
        if line.starts_with("Linux") {
            Self::Linux
        } else if line.starts_with("Darwin") {
            Self::MacOs
        } else if is_windows_uname(line) {
            Self::Windows
        } else {
            Self::Unknown
        }
    }

    /// 面向用户的系统名。
    ///
    /// Linux 返回 `None`：具体发行版由 `/etc/os-release` 的 `PRETTY_NAME`
    /// 精确给出，这里不该用泛称盖掉它。`Unknown` 同样返回 `None`，让状态栏
    /// 徽章自然隐藏，而不是编一个名字出来。
    pub fn display_name(self) -> Option<&'static str> {
        match self {
            Self::Linux | Self::Unknown => None,
            Self::MacOs => Some("macOS"),
            Self::Windows => Some("Windows"),
        }
    }

    /// 该平台能否提供 `/proc` 系列指标。
    pub fn supports_proc_metrics(self) -> bool {
        matches!(self, Self::Linux)
    }
}

/// Git Bash、MSYS2、Cygwin 的 `uname` 报告的是自己的运行时标识，底层仍是
/// Windows：没有 `/proc/stat`，但有 `df` 之类的 POSIX 工具，容易误判。
fn is_windows_uname(line: &str) -> bool {
    ["MINGW", "MSYS", "CYGWIN", "UWIN"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::RemoteOs;

    #[test]
    fn uname_identifies_linux_and_macos() {
        assert_eq!(RemoteOs::from_uname("Linux\n"), RemoteOs::Linux);
        assert_eq!(
            RemoteOs::from_uname("Linux 5.15.0-91-generic\n"),
            RemoteOs::Linux
        );
        assert_eq!(RemoteOs::from_uname("Darwin\n"), RemoteOs::MacOs);
        assert_eq!(
            RemoteOs::from_uname("Darwin Kernel Version 23.4.0: root:xnu-10063\n"),
            RemoteOs::MacOs
        );
    }

    #[test]
    fn windows_runtimes_are_not_mistaken_for_linux() {
        assert_eq!(
            RemoteOs::from_uname("MINGW64_NT-10.0-19045\n"),
            RemoteOs::Windows
        );
        assert_eq!(RemoteOs::from_uname("MSYS_NT-10.0\n"), RemoteOs::Windows);
        assert_eq!(
            RemoteOs::from_uname("CYGWIN_NT-10.0-WOW64\n"),
            RemoteOs::Windows
        );
    }

    /// cmd.exe / PowerShell 里 `uname` 不存在：stdout 为空（报错走 stderr），
    /// 这种情况必须判成 Unknown，不能当成 Linux。
    #[test]
    fn missing_uname_is_unknown_not_linux() {
        assert_eq!(RemoteOs::from_uname(""), RemoteOs::Unknown);
        assert_eq!(RemoteOs::from_uname("\n  \r\n"), RemoteOs::Unknown);
        assert_eq!(RemoteOs::from_uname("FreeBSD\n"), RemoteOs::Unknown);
    }

    #[test]
    fn only_linux_supports_proc_metrics() {
        assert!(RemoteOs::Linux.supports_proc_metrics());
        for os in [RemoteOs::MacOs, RemoteOs::Windows, RemoteOs::Unknown] {
            assert!(!os.supports_proc_metrics(), "{os:?} 不该声称支持 /proc");
        }
    }

    #[test]
    fn display_names_stay_absent_for_linux_and_unknown() {
        assert_eq!(RemoteOs::Linux.display_name(), None);
        assert_eq!(RemoteOs::Unknown.display_name(), None);
        assert_eq!(RemoteOs::MacOs.display_name(), Some("macOS"));
        assert_eq!(RemoteOs::Windows.display_name(), Some("Windows"));
    }
}
