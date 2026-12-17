//! 工作区共享的领域模型、协议契约与终端传输抽象。
//!
//! 目录组织（Why）：模块按子域分治——`model`（领域模型与算法）、
//! `protocol`（线格式、同步与采样解析）、`transport`（终端字节流与控制
//! 句柄契约）；平台路径/权限与加解密信封分别在 `transom-platform` 与
//! `transom-crypto`。根模块只保留最基础的应用契约（命令/事件、错误、ID、
//! 存储 trait、备份文档）。

pub mod backup;
pub mod commands;
pub mod error;
pub mod ids;
pub mod model;
pub mod prompt;
pub mod protocol;
pub mod secrets;
pub mod storage;
pub mod transport;

pub use async_trait::async_trait;

pub use backup::{
    BackupDocument, BackupExportOptions, BackupExportReport, BackupImportOptions, BackupSecret,
    SecretRestoreReport, collect_catalog_secrets,
};
pub use commands::{
    AcpCapabilities, AcpConfigOption, AcpSelectOption, AiAppEvent, AiApprovalDecision,
    AiApprovalDto, AiCommand, AiContextBreakdownDto, AiContextUsageSource, AiGoal, AiGoalDraft,
    AiGoalLink, AiGoalLinkKind, AiGoalStatus, AiGoalStopReason, AiGoalSummary, AiGoalTimelineEvent,
    AiGoalTimelineKind, AiHostTargetDto, AiManagedTaskDto, AiManagedTaskStatus, AiPlanDto,
    AiPlanStepDto, AiPlanStepStatus, AiPromptRequest, AiPromptTargetKind,
    AiProviderCredentialMutation, AiRunStage, AiRunState, AiRunStateMachine,
    AiRunStateTransitionError, AiTerminalContextKind, AiToolCardDto, AiTurnMetricsDto,
    AiUiActionRequest, AiWorkspaceAction, AiWorkspacePanel, AppCommand, AppEvent, ConnectParams,
    ContainerAppEvent, ContainerCommand, DeepLinkRequest, ForwardAppEvent, ForwardCommand,
    GitAppEvent, GitCommand, GitShelfOperation, HostAppEvent, HostCommand, SftpAppEvent,
    SftpCommand, SyncAppEvent, SyncCommand, SystemStats, SystemStatsCapabilities, TerminalAppEvent,
    TerminalCommand, ZmodemAppEvent, ZmodemCommand,
};
pub use commands::{
    AiApprovalGrantDto, AiConversationResourceScope, AiMcpServerConfig, AiPanelCapability,
    AiResourceDiagnostic, AiResourceKind, AiToolCatalogEntry, BUILTIN_TOOL_CATALOG,
};
pub use error::{AppError, ErrorCode, ErrorContext};
pub use ids::{
    ConnectionId, ContainerRequestId, EngineProfileId, FolderId, ForwardId, GitFolderId,
    GitProjectId, GitRequestId, GroupId, IdentityId, SessionId, SnippetId, SplitId, TabId,
    TransferId, TriggerId,
};
pub use model::catalog::{
    CatalogError, DropSide, EngineFolder, FolderInheritedDefaults, MAX_PROXY_JUMP_DEPTH,
    MergePreference, SessionCatalog, SessionFolder, SyncMergeReport, merge_catalogs,
};
pub use model::color::Rgb;
pub use model::completion::{
    CompletionItem, CompletionKind, CompletionPool, echo_lagging, last_token, merged_command,
};
pub use model::container::{
    ComposeAction, ComposeProject, ContainerBlockDeviceIo, ContainerBuildSpec, ContainerConnection,
    ContainerCreateSpec, ContainerDetails, ContainerEndpoint, ContainerEngineInfo,
    ContainerEngineKind, ContainerEngineProfile, ContainerEngineRef, ContainerFileEntry,
    ContainerFileKind, ContainerFileSystemChange, ContainerHealthDetails, ContainerHealthLog,
    ContainerImageDetails, ContainerImageLayer, ContainerImageSummary, ContainerInterfaceIo,
    ContainerLifecycleAction, ContainerMount, ContainerNetworkAttachment, ContainerNetworkDetails,
    ContainerNetworkSpec, ContainerNetworkSummary, ContainerPathChangeKind, ContainerPodAction,
    ContainerPodSummary, ContainerPort, ContainerPortPublish, ContainerProcess,
    ContainerPruneReport, ContainerQuadletAction, ContainerQuadletUnit, ContainerRegistry,
    ContainerRegistryAuth, ContainerState, ContainerStats, ContainerSummary,
    ContainerSystemDiskUsage, ContainerUpdateSpec, ContainerVolumeDetails, ContainerVolumeSummary,
    EngineEvent, ImageLayerProgress, ImageSearchResult, TlsConfig, compose_projects,
    generate_docker_compose, generate_docker_run, is_valid_container_name, short_id,
};
pub use model::file_diff::{DEFAULT_CONTEXT_LINES, DiffHunk, FileDiff, MergeDirection};
pub use model::forward::{
    BindAddress, FORWARD_PRESETS, ForwardKind, ForwardMeter, ForwardPreset, ForwardPresetKind,
    ForwardRule, ForwardState, ForwardStatus, SocksAuth, SocksOptions, TargetAddress,
    format_traffic,
};
pub use model::git::*;
pub use model::git::{GitPushOptions, PushTagsMode, ShelfEntry};
pub use model::history::{HISTORY_LIMIT, record as record_command};
pub use model::host::{HostAction, HostOutcome, ProbeKind};
pub use model::identity::Identity;
pub use model::known_hosts::{
    HostKeyInfo, HostKeyRecord, HostKeyStatus, KnownHostsStore, normalize_host,
};
pub use model::layout::{ActivityBarLayout, ActivityItemId, StatusBarLayout, StatusItemId};
pub use model::mac::{MacAddress, MacParseError, normalize_mac};
pub use model::serial::{SerialPortDescriptor, SerialPortProvider};
pub use model::session::{
    AuthMethod, BlockViewOverride, Connection, FtpConnection, FtpSecurity, HostProtection,
    LocalConnection, MoshConnection, ProxyJumpConfig, RdpColorDepth, RdpConnection, RdpDesktopSize,
    RdpPerformance, RdpSecurity, SerialConnection, SerialDataBits, SerialFlowControl, SerialParity,
    SerialStopBits, Session, SessionOptions, SshConnection, SshHop, StartupCommands,
    TelnetConnection, TelnetOptions, TextEncoding,
};
pub use model::session_appearance::{SessionColor, SessionIcon};
pub use model::settings::{
    AppSettings, AppearanceSettings, AuditSettings, BellStyle, BlockViewSettings, BlockViewStyle,
    DividerColor, DividerSettings, DividerWidth, GitSettings, GitSyncSettings, HistorySettings,
    LogLevel, LogSettings, MonitorSettings, PanelSide, S3SyncSettings, SavedLayout, SavedTabGroup,
    SavedTabTiling, SftpSettings, ShortcutSettings, SidebarStartup, Snippet, SnippetSettings,
    SplitAxis, StartupTabs, SyncBaseline, SyncChannel, SyncEndpoint, SyncSettings, TabPosition,
    UiDensity, UiThemeMode, WebdavSyncSettings, WindowBackgroundMode, WindowSettings,
};
pub use model::terminal::TerminalHighlight;
pub use model::terminal::{
    FOLLOW_UI_THEME, RightClickBehavior, TerminalCursorShape, TerminalInteraction,
    TerminalKeyBinding, TerminalPalette, TerminalProfile,
};
pub use model::theme::{PaletteMode, PresetTheme, preset_themes};
pub use model::trigger::{TriggerAction, TriggerRule, TriggerSettings};
pub use prompt::{PromptInfo, PromptKind};
pub use protocol::proxy::{OutboundProxy, ProxyAuth};
pub use protocol::session_import::{
    ImportedSessionEntry, parse_mobaxterm_sessions, parse_xshell_file, parse_xshell_session,
    scan_xshell_directory,
};
pub use protocol::sftp::{
    ChecksumAlgorithm, PreviewMode, RemoteDeleteTarget, RemoteFile, RemoteMetadata,
    RemoteSearchQuery, RemoteSearchResultItem, RemoteTextMeta, SftpOperation, SudoCapability,
    SudoUnavailable, TransferDirection, TransferStart, TransferSummary, VerifyMode, VerifyOptions,
    format_octal_permissions, format_rwx_permissions, is_safe_file_name, parse_octal_permissions,
    safe_local_join,
};
pub use protocol::sftp_filter::{
    DEFAULT_TRANSFER_EXCLUDES, TransferFilter, TransferMatcher, validate_transfer_filter,
};
pub use protocol::sftp_sync::{
    DirComparison, DirDiffEntry, DirDiffStatus, DirEntryMeta, DirSnapshotEntry, SyncDirection,
    SyncItem, build_dir_comparison,
};
pub use protocol::ssh_config::{parse_ssh_config, parse_ssh_config_with_home};
pub use protocol::ssh_url::{
    DEFAULT_SSH_PORT, SshTarget, is_ssh_url, looks_like_host, parse_ssh_target,
    quick_connect_session,
};
pub use protocol::sync::{
    CloudPullMode, CloudPushMode, CloudSyncTarget, GitSyncResult, SYNC_MAX_DOCUMENT_BYTES,
    SYNC_OBJECT_NAME, SyncCheckReport, SyncDocumentSummary, SyncEventMeta, SyncOperation,
    SyncPullReport, SyncPushReport, SyncRelation, SyncTestReport, SyncTrigger, is_sync_conflict,
    sync_catalog_hash,
};
pub use protocol::system_stats::{
    CoreUsage, FailedServiceInfo, FilesystemUsage, InterfaceRate, OomAlert, PortListeningInfo,
    ProcessInfo, ProcessSort,
};
pub use protocol::traffic::{NetworkTraffic, TrafficCounter};
pub use protocol::zmodem::{ZmodemDirection, ZmodemEvent, ZmodemFinished, ZmodemSettings};
pub use secrets::{ConnectionSecrets, SecretKey, SecretKind, SecretOwner};
pub use storage::{
    BackupService, GitProjectStore, HistoryStore, SecretStore, SessionStore, SettingsStore,
};
pub use transport::{
    SessionCleanup, ShellIntegrationMode, TerminalControl, TerminalControlHandle, TerminalIo,
    TerminalSize,
};
