//! 应用分领域命令枚举定义。
//!
//! 将全局单一的 AppCommand 按照业务领域归类为分领域子命令：
//! - TerminalCommand: Connect, CloseTab, Shutdown
//! - SftpCommand: Sftp（文件操作）, SftpCancel（取消任务）
//! - ForwardCommand: ForwardStart, ForwardStop
//! - HostCommand: DeployPublicKey, RunHostActions, SampleProcesses, SampleProcessCount, KillProcess
//! - SyncCommand: CloudSyncPush, CloudSyncPull, GitSync
//! - ZmodemCommand: ZmodemUpload, ZmodemCancel

mod session;

pub use session::{
    ConnectParams, ForwardCommand, HostCommand, SftpCommand, SyncCommand, TerminalCommand,
    ZmodemCommand,
};
