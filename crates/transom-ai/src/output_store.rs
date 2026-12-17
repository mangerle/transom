//! 会话级超大工具输出句柄池（`ToolOutputStore`）。
//!
//! 设计原理（Why）：
//! - 远端日志、容器输出或大配置文件动辄数万字符，直接截断会丢失中间关键报错；
//! - 超出阈值的输出存入有界内存池并返回 `output_id` 与头尾预览，模型可按行偏移或关键字按需分页读取；
//! - 采用条目数上限（64 条）与总字节上限（16 MiB）双保险 LRU 淘汰，彻底杜绝内存无限增长；
//! - 读取时锁内只取得 `Arc` 快照并刷新 LRU，分页和关键字扫描全部在锁外完成，
//!   异步调用再通过阻塞线程池隔离大文本 CPU 开销。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::ConversationId;
use crate::compaction::{DEFAULT_TOOL_OUTPUT_LIMIT, clip_head_tail, strip_ansi};
use crate::redact::redact_secrets_for_model;
use transom_ai_contracts::error::ToolError;

/// 句柄池最大缓存条目数。
pub const MAX_STORED_OUTPUTS: usize = 64;

/// 句柄池总字节上限（16 MiB）。
pub const MAX_STORE_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// 全局同时保留的对话级输出池数量上限。
pub const MAX_CONVERSATION_OUTPUT_STORES: usize = 4;

/// 单次分页读取默认行数。
pub const DEFAULT_READ_LINES: usize = 120;

/// 单次分页读取最大行数。
pub const MAX_READ_LINES: usize = 300;

/// 持久化工具输出工件载荷。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredOutputArtifact {
    pub tool_name: String,
    pub text: String,
}

/// 工具输出工件持久化后端；由控制平面绑定 `AiStore` 提供跨重启恢复能力。
#[async_trait]
pub trait OutputArtifactBackend: Send + Sync {
    async fn save_artifact(
        &self,
        output_id: &str,
        tool_name: &str,
        text: &str,
    ) -> Result<(), String>;
    async fn load_artifact(&self, output_id: &str) -> Result<Option<StoredOutputArtifact>, String>;
}

#[derive(Debug)]
struct StoredOutput {
    tool_name: String,
    text: String,
    line_count: usize,
    byte_len: usize,
}

/// 线程安全的会话级工具输出句柄池。
pub struct ToolOutputStore {
    inner: Mutex<StoreInner>,
    max_entries: usize,
    max_total_bytes: usize,
    backend: Option<Arc<dyn OutputArtifactBackend>>,
}

impl std::fmt::Debug for ToolOutputStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolOutputStore")
            .field("max_entries", &self.max_entries)
            .field("max_total_bytes", &self.max_total_bytes)
            .field("persistent", &self.backend.is_some())
            .finish()
    }
}

#[derive(Debug, Default)]
struct StoreInner {
    entries: HashMap<String, Arc<StoredOutput>>,
    order: VecDeque<String>,
    total_bytes: usize,
}

impl ToolOutputStore {
    /// 创建空的输出句柄池。
    pub fn new() -> Self {
        Self::with_limits(MAX_STORED_OUTPUTS, MAX_STORE_TOTAL_BYTES)
    }

    /// 创建绑定持久化后端的输出句柄池。
    pub fn with_backend(backend: Arc<dyn OutputArtifactBackend>) -> Self {
        Self {
            inner: Mutex::new(StoreInner::default()),
            max_entries: MAX_STORED_OUTPUTS,
            max_total_bytes: MAX_STORE_TOTAL_BYTES,
            backend: Some(backend),
        }
    }

    /// 创建指定条目数与字节上限的输出句柄池。
    pub fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(StoreInner::default()),
            max_entries: max_entries.max(1),
            max_total_bytes: max_total_bytes.max(1),
            backend: None,
        }
    }

    /// 清洗 ANSI 并遮蔽明文密钥，超限时落池返回带 `output_id` 的头尾预览。
    pub fn store_and_preview(
        &self,
        tool_name: &str,
        raw: &str,
        max_preview_chars: usize,
    ) -> String {
        let cleaned = redact_secrets_for_model(&strip_ansi(raw));
        if max_preview_chars < 64
            || cleaned.len() <= max_preview_chars
            || cleaned.chars().count() <= max_preview_chars
        {
            return cleaned;
        }

        let text = cleaned;
        let line_count = text.lines().count().max(1);
        let byte_len = text.len();
        let id = format!("out-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let preview = clip_head_tail(&text, max_preview_chars);

        let inserted = self.insert(
            id.clone(),
            StoredOutput {
                tool_name: tool_name.to_owned(),
                text,
                line_count,
                byte_len,
            },
        );
        if !inserted {
            return format!(
                "{preview}\n\n[完整输出超过缓存上限: {line_count} 行 / {byte_len} 字节，未生成 output_id]"
            );
        }

        format!(
            "{preview}\n\n[完整输出已缓存: output_id={id}，共 {line_count} 行 / {byte_len} 字节；\
            如需查看中间片段或检索关键字，请调用 read_tool_output(output_id=\"{id}\")]"
        )
    }

    /// 异步落盘超限工具输出并返回带 `output_id` 的预览。
    ///
    /// 与同步内存版共用清洗、脱敏与截断规则；配置持久化后端时先落盘成功再返回句柄，
    /// 避免模型在重启后看到失效的 `output_id`。
    pub async fn store_and_preview_async(
        &self,
        tool_name: &str,
        raw: &str,
        max_preview_chars: usize,
    ) -> String {
        let cleaned = redact_secrets_for_model(&strip_ansi(raw));
        if max_preview_chars < 64
            || cleaned.len() <= max_preview_chars
            || cleaned.chars().count() <= max_preview_chars
        {
            return cleaned;
        }
        let line_count = cleaned.lines().count().max(1);
        let byte_len = cleaned.len();
        let preview = clip_head_tail(&cleaned, max_preview_chars);
        if byte_len > self.max_total_bytes {
            return format!(
                "{preview}\n\n[完整输出超过缓存上限: {line_count} 行 / {byte_len} 字节，未生成 output_id]"
            );
        }
        let id = format!("out-{}", &Uuid::new_v4().simple().to_string()[..8]);
        if let Some(backend) = self.backend.clone()
            && let Err(err) = backend.save_artifact(&id, tool_name, &cleaned).await
        {
            log::warn!("持久化工具输出工件失败（{tool_name}）: {err}");
            return format!("{preview}\n\n[完整输出持久化失败，未生成 output_id: {err}]");
        }
        let stored = StoredOutput {
            tool_name: tool_name.to_owned(),
            text: cleaned,
            line_count,
            byte_len,
        };
        if !self.insert(id.clone(), stored) && self.backend.is_none() {
            return format!(
                "{preview}\n\n[完整输出超过缓存上限: {line_count} 行 / {byte_len} 字节，未生成 output_id]"
            );
        }
        format!(
            "{preview}\n\n[完整输出已缓存: output_id={id}，共 {line_count} 行 / {byte_len} 字节；\
            如需查看中间片段或检索关键字，请调用 read_tool_output(output_id=\"{id}\")]"
        )
    }

    /// 按行偏移或关键字分页读取已缓存的工具输出。
    ///
    /// # Errors
    /// 当 `output_id` 不存在或已被淘汰时返回 [`ToolError::InvalidArguments`]。
    pub fn read(
        &self,
        output_id: &str,
        offset_line: usize,
        limit_lines: usize,
        pattern: Option<&str>,
    ) -> Result<String, ToolError> {
        let entry = self.snapshot(output_id)?;
        Ok(render_page(
            &entry,
            output_id,
            offset_line,
            limit_lines,
            pattern,
        ))
    }

    /// 在阻塞线程池中完成分页和关键字扫描，避免大输出检索占用异步运行时线程。
    ///
    /// # Errors
    /// 当 `output_id` 不存在、已被淘汰，或阻塞读取任务异常结束时返回错误。
    pub async fn read_async(
        &self,
        output_id: &str,
        offset_line: usize,
        limit_lines: usize,
        pattern: Option<&str>,
    ) -> Result<String, ToolError> {
        let entry = match self.snapshot(output_id) {
            Ok(entry) => entry,
            Err(cache_error) => {
                let Some(backend) = self.backend.clone() else {
                    return Err(cache_error);
                };
                let Some(artifact) = backend.load_artifact(output_id).await.map_err(|error| {
                    ToolError::ExecutionFailed {
                        tool: "read_tool_output",
                        reason: format!("读取持久化输出工件失败（{output_id}）: {error}"),
                    }
                })?
                else {
                    return Err(cache_error);
                };
                let entry = Arc::new(StoredOutput {
                    tool_name: artifact.tool_name,
                    line_count: artifact.text.lines().count().max(1),
                    byte_len: artifact.text.len(),
                    text: artifact.text,
                });
                self.insert_arc(output_id.to_owned(), entry.clone());
                entry
            }
        };
        let output_id = output_id.to_owned();
        let pattern = pattern.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            render_page(
                &entry,
                &output_id,
                offset_line,
                limit_lines,
                pattern.as_deref(),
            )
        })
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            tool: "read_tool_output",
            reason: format!("阻塞读取任务异常结束: {error}"),
        })
    }

    /// 锁内只复制轻量 `Arc` 快照并刷新 LRU，文本扫描全部在锁外完成。
    fn snapshot(&self, output_id: &str) -> Result<Arc<StoredOutput>, ToolError> {
        let mut guard = self.inner.lock();
        let Some(entry) = guard.entries.get(output_id).cloned() else {
            return Err(ToolError::InvalidArguments {
                tool: "read_tool_output",
                reason: format!("未找到输出句柄 {output_id}（可能已过期或被容量淘汰）"),
            });
        };
        if let Some(pos) = guard.order.iter().position(|id| id == output_id) {
            guard.order.remove(pos);
            guard.order.push_back(output_id.to_owned());
        }
        Ok(entry)
    }

    fn insert(&self, id: String, item: StoredOutput) -> bool {
        self.insert_arc(id, Arc::new(item))
    }

    fn insert_arc(&self, id: String, item: Arc<StoredOutput>) -> bool {
        let mut guard = self.inner.lock();
        if item.byte_len > self.max_total_bytes {
            return false;
        }
        while guard.order.len() >= self.max_entries
            || guard.total_bytes.saturating_add(item.byte_len) > self.max_total_bytes
        {
            let Some(oldest_id) = guard.order.pop_front() else {
                break;
            };
            if let Some(removed) = guard.entries.remove(&oldest_id) {
                guard.total_bytes = guard.total_bytes.saturating_sub(removed.byte_len);
            }
        }
        guard.total_bytes = guard.total_bytes.saturating_add(item.byte_len);
        guard.order.push_back(id.clone());
        guard.entries.insert(id, item);
        true
    }
}

impl Default for ToolOutputStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 在锁外根据不可变快照完成分页、关键字过滤与格式化。
fn render_page(
    entry: &StoredOutput,
    output_id: &str,
    offset_line: usize,
    limit_lines: usize,
    pattern: Option<&str>,
) -> String {
    let limit = if limit_lines == 0 {
        DEFAULT_READ_LINES
    } else {
        limit_lines.clamp(1, MAX_READ_LINES)
    };
    let total = entry.line_count;
    let query = pattern.map(str::trim).filter(|s| !s.is_empty());

    let body = if let Some(pat) = query {
        let pat_is_ascii = pat.is_ascii();
        let pat_lower = (!pat_is_ascii).then(|| pat.to_lowercase());
        let pat_bytes = pat.as_bytes();
        let matched: Vec<String> = entry
            .text
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                if pat_is_ascii {
                    contains_ignore_ascii_case(line.as_bytes(), pat_bytes)
                } else {
                    let lower_pat = pat_lower.as_deref().unwrap_or("");
                    line.to_lowercase().contains(lower_pat)
                }
            })
            .skip(offset_line)
            .take(limit)
            .map(|(idx, line)| format!("L{}: {line}", idx + 1))
            .collect();
        if matched.is_empty() {
            format!(
                "[句柄 {output_id}（工具: {}，共 {total} 行）未匹配到关键字 \"{pat}\"（offset={offset_line}）]",
                entry.tool_name
            )
        } else {
            format!(
                "[句柄 {output_id} 关键字 \"{pat}\" 匹配结果，共返回 {} 行（offset={offset_line}）]\n{}",
                matched.len(),
                matched.join("\n")
            )
        }
    } else {
        let start = offset_line.min(total);
        let slice: Vec<String> = entry
            .text
            .lines()
            .enumerate()
            .skip(start)
            .take(limit)
            .map(|(idx, line)| format!("L{}: {line}", idx + 1))
            .collect();
        let shown = slice.len();
        let remaining = total.saturating_sub(start.saturating_add(shown));
        format!(
            "[句柄 {output_id}（工具: {}），显示 L{}..L{} / 共 {total} 行，剩余 {remaining} 行]\n{}",
            entry.tool_name,
            start.saturating_add(1),
            start.saturating_add(shown),
            slice.join("\n")
        )
    };

    clip_head_tail(&body, DEFAULT_TOOL_OUTPUT_LIMIT)
}

/// 仅按 ASCII 忽略大小写匹配字节切片，避免逐行分配临时 `String`。
fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// 进程级对话输出池 LRU，控制同时存活的对话数量。
pub struct ToolOutputStorePool {
    inner: Mutex<OutputStorePoolInner>,
    max_entries: usize,
    backend: Option<Arc<dyn OutputArtifactBackend>>,
}

impl std::fmt::Debug for ToolOutputStorePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolOutputStorePool")
            .field("max_entries", &self.max_entries)
            .field("persistent", &self.backend.is_some())
            .finish()
    }
}

#[derive(Debug)]
struct OutputStorePoolInner {
    entries: HashMap<String, Arc<ToolOutputStore>>,
    order: VecDeque<String>,
}

impl Default for ToolOutputStorePool {
    fn default() -> Self {
        Self::new(MAX_CONVERSATION_OUTPUT_STORES)
    }
}

impl ToolOutputStorePool {
    /// 创建最多保留 `max_entries` 个对话输出池的进程级 LRU。
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: Mutex::new(OutputStorePoolInner {
                entries: HashMap::with_capacity(max_entries.max(1)),
                order: VecDeque::with_capacity(max_entries.max(1)),
            }),
            max_entries: max_entries.max(1),
            backend: None,
        }
    }

    /// 创建绑定持久化后端的进程级输出池。
    pub fn with_backend(backend: Arc<dyn OutputArtifactBackend>) -> Self {
        Self {
            max_entries: MAX_CONVERSATION_OUTPUT_STORES,
            backend: Some(backend),
            ..Self::new(MAX_CONVERSATION_OUTPUT_STORES)
        }
    }

    /// 获取或创建指定对话的输出池，并刷新其 LRU 位置。
    pub fn get_or_create(&self, conversation_id: &ConversationId) -> Arc<ToolOutputStore> {
        let mut guard = self.inner.lock();
        if let Some(store) = guard.entries.get(conversation_id.as_str()).cloned() {
            if let Some(pos) = guard
                .order
                .iter()
                .position(|id| id == conversation_id.as_str())
            {
                guard.order.remove(pos);
            }
            guard.order.push_back(conversation_id.to_string());
            return store;
        }

        while guard.entries.len() >= self.max_entries {
            let Some(oldest) = guard.order.pop_front() else {
                break;
            };
            guard.entries.remove(&oldest);
        }
        let store = Arc::new(match &self.backend {
            Some(backend) => ToolOutputStore::with_backend(backend.clone()),
            None => ToolOutputStore::new(),
        });
        guard
            .entries
            .insert(conversation_id.to_string(), store.clone());
        guard.order.push_back(conversation_id.to_string());
        store
    }

    /// 删除指定对话的输出池。
    pub fn remove(&self, conversation_id: &ConversationId) {
        let mut guard = self.inner.lock();
        guard.entries.remove(conversation_id.as_str());
        if let Some(pos) = guard
            .order
            .iter()
            .position(|id| id == conversation_id.as_str())
        {
            guard.order.remove(pos);
        }
    }

    /// 清空全部对话输出池。
    pub fn clear(&self) {
        let mut guard = self.inner.lock();
        guard.entries.clear();
        guard.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_STORED_OUTPUTS, ToolOutputStore, ToolOutputStorePool};

    #[test]
    fn small_output_passes_through_without_handle() {
        let store = ToolOutputStore::new();
        let out = store.store_and_preview("remote_exec", "\x1b[32mok\x1b[0m", 1_000);
        assert_eq!(out, "ok");
    }

    #[test]
    fn large_output_spills_to_store_and_supports_paging_and_search() {
        let store = ToolOutputStore::new();
        let mut lines = Vec::with_capacity(300);
        for i in 1..=300 {
            if i == 150 {
                lines.push("line 150 FATAL_OOM_MARKER happened here".to_owned());
            } else {
                lines.push(format!("line {i:03} padding {}", "x".repeat(40)));
            }
        }
        let raw = lines.join("\n");
        let preview = store.store_and_preview("remote_exec", &raw, 800);
        let marker = "output_id=";
        let start = preview.find(marker).expect("必须包含 output_id") + marker.len();
        let id: String = preview[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();

        let page = store.read(&id, 148, 5, None).expect("分页读取应成功");
        assert!(page.contains("L150: line 150 FATAL_OOM_MARKER"));

        let search = store
            .read(&id, 0, 10, Some("fatal_oom_marker"))
            .expect("关键字检索应成功");
        assert!(search.contains("L150: line 150 FATAL_OOM_MARKER"));
    }

    #[tokio::test]
    async fn async_search_runs_against_snapshot() {
        let store = ToolOutputStore::new();
        let raw = (1..=300)
            .map(|index| {
                if index == 220 {
                    "line 220 NEEDLE_FOR_ASYNC_READ".to_owned()
                } else {
                    format!("line {index:03} padding {}", "x".repeat(32))
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let preview = store.store_and_preview("remote_exec", &raw, 800);
        let marker = "output_id=";
        let start = preview.find(marker).expect("必须包含 output_id") + marker.len();
        let id: String = preview[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();

        let result = store
            .read_async(&id, 0, 10, Some("needle_for_async_read"))
            .await
            .expect("异步关键字检索应成功");
        assert!(result.contains("L220: line 220 NEEDLE_FOR_ASYNC_READ"));
    }

    #[test]
    fn evicts_oldest_when_capacity_exceeded() {
        let store = ToolOutputStore::new();
        let payload = "a".repeat(200);
        let mut first_id = String::new();
        for idx in 0..=MAX_STORED_OUTPUTS {
            let preview = store.store_and_preview("remote_exec", &payload, 100);
            if idx == 0 {
                let pos = preview.find("output_id=").expect("包含句柄") + 10;
                first_id = preview[pos..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
            }
        }
        assert!(store.read(&first_id, 0, 10, None).is_err());
    }

    #[test]
    fn reading_output_refreshes_lru_position() {
        let store = ToolOutputStore::new();
        let payload = "a".repeat(200);
        let mut ids = Vec::with_capacity(MAX_STORED_OUTPUTS);
        for _ in 0..MAX_STORED_OUTPUTS {
            let preview = store.store_and_preview("remote_exec", &payload, 100);
            let pos = preview.find("output_id=").expect("包含句柄") + 10;
            ids.push(
                preview[pos..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect::<String>(),
            );
        }
        store.read(&ids[0], 0, 10, None).expect("首次读取应成功");
        let preview = store.store_and_preview("remote_exec", &payload, 100);
        assert!(preview.contains("output_id="));
        assert!(store.read(&ids[0], 0, 10, None).is_ok());
        assert!(store.read(&ids[1], 0, 10, None).is_err());
    }

    #[test]
    fn conversation_pool_evicts_least_recently_used_entry() {
        let pool = ToolOutputStorePool::new(2);
        let first = pool.get_or_create(&crate::ConversationId::from("conversation-a"));
        let second = pool.get_or_create(&crate::ConversationId::from("conversation-b"));
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &pool.get_or_create(&crate::ConversationId::from("conversation-a"))
        ));
        let third = pool.get_or_create(&crate::ConversationId::from("conversation-c"));
        assert!(!std::sync::Arc::ptr_eq(&first, &third));
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &pool.get_or_create(&crate::ConversationId::from("conversation-a"))
        ));
        assert!(!std::sync::Arc::ptr_eq(
            &second,
            &pool.get_or_create(&crate::ConversationId::from("conversation-b"))
        ));
    }

    #[test]
    fn oversized_output_never_returns_a_dangling_handle() {
        let store = ToolOutputStore::with_limits(2, 100);
        let preview = store.store_and_preview("remote_exec", &"a".repeat(200), 80);

        assert!(!preview.contains("output_id="));
        assert!(preview.contains("未生成 output_id"));
    }
    struct MemoryArtifactBackend {
        entries: parking_lot::Mutex<std::collections::HashMap<String, super::StoredOutputArtifact>>,
    }

    #[async_trait::async_trait]
    impl super::OutputArtifactBackend for MemoryArtifactBackend {
        async fn save_artifact(
            &self,
            output_id: &str,
            tool_name: &str,
            text: &str,
        ) -> Result<(), String> {
            self.entries.lock().insert(
                output_id.to_owned(),
                super::StoredOutputArtifact {
                    tool_name: tool_name.to_owned(),
                    text: text.to_owned(),
                },
            );
            Ok(())
        }

        async fn load_artifact(
            &self,
            output_id: &str,
        ) -> Result<Option<super::StoredOutputArtifact>, String> {
            Ok(self.entries.lock().get(output_id).cloned())
        }
    }

    #[tokio::test]
    async fn persisted_output_survives_store_recreation() {
        let backend = std::sync::Arc::new(MemoryArtifactBackend {
            entries: parking_lot::Mutex::new(std::collections::HashMap::new()),
        });
        let store = ToolOutputStore::with_backend(backend.clone());
        let raw = format!(
            "{}needle_for_persisted_read{}",
            "x".repeat(900),
            "y".repeat(900)
        );
        let preview = store
            .store_and_preview_async("remote_exec", &raw, 120)
            .await;
        let id = preview
            .split_once("output_id=")
            .and_then(|(_, rest)| rest.split('，').next())
            .expect("预览应包含 output_id")
            .to_owned();
        drop(store);

        let fresh = ToolOutputStore::with_backend(backend);
        let page = fresh
            .read_async(&id, 0, 10, Some("needle_for_persisted_read"))
            .await
            .expect("重建输出池后应从持久化后端恢复内容");
        assert!(page.contains("needle_for_persisted_read"));
    }
}
