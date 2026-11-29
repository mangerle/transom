//! AI 知识语料（长期记忆与自定义技能 Markdown）扫描与指纹计算。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::AiStore;

/// 知识语料目录的轻量元数据指纹，用于跨轮次判断 BM25 索引缓存是否有效。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnowledgeFingerprint {
    pub file_count: usize,
    pub total_bytes: u64,
    pub latest_mtime_nanos: u128,
}

/// 单条知识语料文档的语义载体（已剥离宿主机绝对路径）。
#[derive(Clone, Debug)]
pub struct KnowledgeDoc {
    pub source: String,
    pub title: String,
    pub content: String,
}

impl AiStore {
    /// 用于区分不同 `AiStore` 实例的缓存作用域标识（不暴露底层文件路径）。
    pub fn knowledge_scope_id(&self) -> String {
        self.root.display().to_string()
    }

    /// 计算记忆与自定义技能目录的轻量指纹，避免每次检索全量读取文件。
    pub fn knowledge_fingerprint(&self) -> KnowledgeFingerprint {
        let mut fp = KnowledgeFingerprint {
            file_count: 0,
            total_bytes: 0,
            latest_mtime_nanos: 0,
        };
        let mut stack: Vec<PathBuf> = vec![self.root.join("memory"), self.custom_skills_dir()];
        while let Some(dir) = stack.pop() {
            if fp.file_count >= 128 || !dir.exists() {
                continue;
            }
            let Ok(read_dir) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in read_dir.flatten() {
                if fp.file_count >= 128 {
                    break;
                }
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("md")
                    && let Ok(meta) = entry.metadata()
                    && meta.len() <= 128 * 1024
                {
                    fp.file_count += 1;
                    fp.total_bytes = fp.total_bytes.saturating_add(meta.len());
                    if let Ok(mtime) = meta.modified()
                        && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
                    {
                        fp.latest_mtime_nanos = fp.latest_mtime_nanos.max(dur.as_nanos());
                    }
                }
            }
        }
        fp
    }

    /// 收集记忆与自定义技能目录下的全部 Markdown 语料。
    pub fn collect_knowledge_docs(&self) -> Vec<KnowledgeDoc> {
        let dirs = [self.root.join("memory"), self.custom_skills_dir()];
        let mut docs = Vec::new();
        for dir in &dirs {
            collect_markdown_docs(dir, dir, &mut docs);
        }
        docs
    }
}

fn collect_markdown_docs(base: &Path, root_dir: &Path, out: &mut Vec<KnowledgeDoc>) {
    let mut stack = vec![root_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= 128 || !dir.exists() {
            continue;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            if out.len() >= 128 {
                break;
            }
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("md")
                && let Ok(meta) = entry.metadata()
                && meta.len() <= 128 * 1024
                && let Ok(content) = fs::read_to_string(&path)
            {
                let rel = path
                    .strip_prefix(base)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                let title = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("note")
                    .to_owned();
                out.push(KnowledgeDoc {
                    source: rel,
                    title,
                    content,
                });
            }
        }
    }
}
