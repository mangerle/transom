//! 虚拟列表闭包守卫：回调执行期间实体已被写借用，闭包内不得再读/写同一实体。
//!
//! # 设计原理（Why）
//! `v_virtual_list(entity, ...)` 的构建闭包是在 `Entity::update` 的借用内部执行的
//! （`measure_item` → `update_entity`）。闭包里若再 `entity.read(cx)`，GPUI 会以
//! "cannot read X while it is already being updated" 直接 panic，而且只在列表真正
//! 渲染出条目时才触发，跳过了空列表阶段的测试。
//!
//! # 代价与局限
//! 文本扫描按花括号配对截取闭包体，注释与字符串里的花括号会干扰配对；这类写法在
//! 业务代码里极少，命中后人工核对即可。

use crate::common::{normalized_path, walkdir_like};
use std::path::Path;

/// 截取 `marker` 之后第一个 `move |` 闭包的函数体（含首尾花括号）。
fn closure_body_after<'a>(source: &'a str, marker: &str) -> Option<&'a str> {
    let start = source.find(marker)?;
    let after = &source[start..];
    let body_rel = after.find("move |")?;
    let brace_rel = after[body_rel..].find('{')? + body_rel;
    let mut depth = 0usize;
    for (offset, ch) in after[brace_rel..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&after[brace_rel..brace_rel + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// 虚拟列表闭包内回读实体：返回违规的 `文件:行` 列表。
fn entity_reborrow_in_virtual_list(path: &str, source: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut cursor = 0usize;
    while let Some(found) = source[cursor..].find("v_virtual_list(") {
        let at = cursor + found;
        let Some(body) = closure_body_after(&source[at..], "v_virtual_list(") else {
            cursor = at + "v_virtual_list(".len();
            continue;
        };
        for pattern in [".read(cx)", ".update(cx"] {
            if body.contains(pattern) {
                let line = source[..at].lines().count();
                hits.push(format!("{path}:{line}: 虚拟列表闭包内不得调用 {pattern}"));
            }
        }
        cursor = at + "v_virtual_list(".len();
    }
    hits
}

/// 生产源码中所有虚拟列表闭包都不得回读同一个实体。
#[test]
fn virtual_list_closures_do_not_reborrow_entity() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        let path = normalized_path(&entry);
        offenders.extend(entity_reborrow_in_virtual_list(&path, &content));
    }
    assert!(
        offenders.is_empty(),
        "虚拟列表闭包执行时实体已被写借用，闭包内回读会触发 GPUI 双重租借 panic；\
         请改用回调传入的实体参数或闭包外快照：\n{}",
        offenders.join("\n")
    );
}

/// 守卫自检：闭包体内的回读要命中，闭包外的回读不误报。
#[test]
fn virtual_list_scan_recognises_closure_scope() {
    let bad = r#"let list = v_virtual_list(
    entity.clone(),
    id,
    sizes,
    move |this, range, _window, cx| {
        range.map(|i| this.row(i, &context.workspace.read(cx))).collect()
    },
);"#;
    assert_eq!(entity_reborrow_in_virtual_list("bad.rs", bad).len(), 1);

    let good = r#"let list = v_virtual_list(
    entity.clone(),
    id,
    sizes,
    move |this, range, _window, _cx| {
        range.map(|i| this.row(i)).collect()
    },
);
let snapshot = context.workspace.read(cx);"#;
    assert!(entity_reborrow_in_virtual_list("good.rs", good).is_empty());
}
