use std::collections::HashSet;

use crate::domain::model::{
    ClipboardItem, RecycleBinItem, parse_iso8601_epoch_nanos, parse_iso8601_epoch_secs,
};

/// 剪贴板最大允许置顶数量（文本与图片共享 3 个名额；超限时 FIFO 自动顶替最早置顶项退回普通区）。
pub const MAX_PINNED_ITEMS: usize = 3;

/// 剪贴板非置顶文本保留上限有效区间 `[100, 500]`。
pub const MIN_PASTE_MAX_ITEMS: i32 = 100;
pub const MAX_PASTE_MAX_ITEMS: i32 = 500;

/// 非置顶图片缓存默认空间上限（MB，当配置值 `<= 0` 时兜底使用）。
pub const DEFAULT_IMAGE_MAX_STORAGE_MB: i32 = 100;

/// 孤立图片缓存文件清理宽限期（3 分钟 = 180 秒，防止异步入队误删）。
pub const ORPHAN_IMAGE_GRACE_SECS: i64 = 180;

/// 回收站默认保留天数兜底值。
pub const DEFAULT_RECYCLE_BIN_RETENTION_DAYS: i32 = 60;

fn pinned_sort_key(item: &ClipboardItem) -> i128 {
    item.pinned_at
        .as_deref()
        .and_then(parse_iso8601_epoch_nanos)
        .or_else(|| parse_iso8601_epoch_nanos(&item.created_at))
        .unwrap_or(0)
}

/// 将剪贴板列表稳定排序为：置顶区按 `(PinnedAt ?? CreatedAt)` 降序在前，非置顶区保留相对顺序在后。
pub fn sort_pinned_first(items: &mut Vec<ClipboardItem>) {
    let mut pinned: Vec<ClipboardItem> = Vec::new();
    let mut unpinned: Vec<ClipboardItem> = Vec::new();
    for item in items.drain(..) {
        if item.is_pinned {
            pinned.push(item);
        } else {
            unpinned.push(item);
        }
    }
    pinned.sort_by_key(|a| std::cmp::Reverse(pinned_sort_key(a)));
    items.extend(pinned);
    items.extend(unpinned);
}

/// 启动加载时的全量排序与置顶上限收口：
/// - 置顶区按 `(PinnedAt ?? CreatedAt)` 降序；
/// - 非置顶区按 `CreatedAt` 降序；
/// - 若存在超出 [`MAX_PINNED_ITEMS`] 的旧置顶项，按置顶时间自动将最早的多余置顶转为普通项（不丢数据）。
///
/// 返回 `true` 表示发生了旧置顶超限降级，调用方可同步落盘。
pub fn sort_on_load(items: &mut Vec<ClipboardItem>) -> bool {
    let mut pinned: Vec<ClipboardItem> = Vec::new();
    let mut unpinned: Vec<ClipboardItem> = Vec::new();
    for item in items.drain(..) {
        if item.is_pinned {
            pinned.push(item);
        } else {
            unpinned.push(item);
        }
    }
    pinned.sort_by_key(|a| std::cmp::Reverse(pinned_sort_key(a)));
    unpinned.sort_by(|a, b| {
        let ta = parse_iso8601_epoch_nanos(&a.created_at).unwrap_or(0);
        let tb = parse_iso8601_epoch_nanos(&b.created_at).unwrap_or(0);
        tb.cmp(&ta)
    });
    items.extend(pinned);
    items.extend(unpinned);
    enforce_pin_limit(items, MAX_PINNED_ITEMS)
}

/// 强制保障置顶数量不超过 `max_pinned`：按置顶时间保留最新 `max_pinned` 条，
/// 其余最早置顶项自动取消置顶并按原 `created_at` 退回普通区（绝不丢数据）。
pub fn enforce_pin_limit(items: &mut Vec<ClipboardItem>, max_pinned: usize) -> bool {
    let pinned_count = items.iter().filter(|i| i.is_pinned).count();
    if pinned_count <= max_pinned {
        return false;
    }

    sort_pinned_first(items);
    let excess = pinned_count - max_pinned;
    let mut demoted = Vec::with_capacity(excess);
    // 置顶区位于 0..pinned_count 且按置顶时间降序，尾部 max_pinned..pinned_count 为最早置顶项
    for _ in 0..excess {
        let mut item = items.remove(max_pinned);
        item.is_pinned = false;
        item.pinned_at = None;
        demoted.push(item);
    }

    for item in demoted {
        let unpinned_start = items.iter().filter(|i| i.is_pinned).count();
        let insert_idx = compute_unpin_insert_index(items, unpinned_start, &item.created_at);
        items.insert(insert_idx, item);
    }
    true
}

/// 公共去重并继承置顶态辅助（文本与图片去重共用同一形状）。
fn dedup_and_inherit_pin<F>(
    items: &mut Vec<ClipboardItem>,
    new_item: &mut ClipboardItem,
    mut is_dup: F,
) -> Vec<ClipboardItem>
where
    F: FnMut(&ClipboardItem) -> bool,
{
    let mut removed = Vec::new();
    let mut inherited_pinned = false;
    let mut inherited_pinned_at: Option<String> = None;

    let mut idx = 0;
    while idx < items.len() {
        if is_dup(&items[idx]) {
            let old = items.remove(idx);
            if old.is_pinned && !inherited_pinned {
                inherited_pinned = true;
                inherited_pinned_at = old.pinned_at.clone();
            }
            removed.push(old);
        } else {
            idx += 1;
        }
    }

    if inherited_pinned {
        new_item.is_pinned = true;
        new_item.pinned_at = inherited_pinned_at;
    }
    removed
}

/// 新增一条剪贴板条目并执行去重、置顶继承、跳顶插入、置顶上限兜底与非置顶文本折半淘汰。
///
/// 返回所有被去重替换或超限淘汰的旧条目（调用方据此清理可能存在的旧图片磁盘文件）。
pub fn add_clipboard_item(
    items: &mut Vec<ClipboardItem>,
    mut new_item: ClipboardItem,
    enable_text_deduplication: bool,
    paste_max_items: i32,
) -> Vec<ClipboardItem> {
    let mut removed = Vec::new();

    if new_item.is_text() {
        let new_trimmed = new_item.content.as_deref().unwrap_or("").trim().to_string();
        if new_trimmed.is_empty() {
            return removed;
        }

        if enable_text_deduplication {
            removed.extend(dedup_and_inherit_pin(items, &mut new_item, |it| {
                it.is_text() && it.content.as_deref().unwrap_or("").trim() == new_trimmed
            }));
        } else {
            // 关闭文本去重时，仅与最新一条非置顶文本相同时忽略
            if let Some(latest_unpinned_text) = items.iter().find(|i| !i.is_pinned && i.is_text())
                && latest_unpinned_text.content.as_deref().unwrap_or("").trim() == new_trimmed
            {
                return removed;
            }
        }
    } else if new_item.is_image()
        && let Some(hash) = new_item.image_hash.clone()
        && !hash.is_empty()
    {
        // 图片始终按 64 位大写 HEX SHA-256 去重并继承置顶态
        removed.extend(dedup_and_inherit_pin(items, &mut new_item, |it| {
            it.is_image() && it.image_hash.as_deref() == Some(hash.as_str())
        }));
    }

    if new_item.is_pinned {
        items.insert(0, new_item);
        sort_pinned_first(items);
    } else {
        let pinned_count = items.iter().filter(|i| i.is_pinned).count();
        items.insert(pinned_count, new_item);
    }

    let _ = enforce_pin_limit(items, MAX_PINNED_ITEMS);
    let evicted = enforce_max_text_capacity(items, paste_max_items);
    removed.extend(evicted);
    removed
}

/// 清空全部非置顶剪贴板条目（严格保留全部置顶项），返回被移除的条目列表供清理对应磁盘图片。
pub fn clear_unpinned_items(items: &mut Vec<ClipboardItem>) -> Vec<ClipboardItem> {
    let mut kept = Vec::with_capacity(items.len());
    let mut removed = Vec::new();
    for item in items.drain(..) {
        if item.is_pinned {
            kept.push(item);
        } else {
            removed.push(item);
        }
    }
    *items = kept;
    removed
}

/// 对非置顶文本条目执行超限折半淘汰（置顶项与图片项完全豁免）。
pub fn enforce_max_text_capacity(
    items: &mut Vec<ClipboardItem>,
    paste_max_items: i32,
) -> Vec<ClipboardItem> {
    let max_items = paste_max_items.clamp(MIN_PASTE_MAX_ITEMS, MAX_PASTE_MAX_ITEMS) as usize;
    let unpinned_text_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| (item.is_text() && !item.is_pinned).then_some(idx))
        .collect();

    if unpinned_text_indices.len() <= max_items {
        return Vec::new();
    }

    let keep_count = (max_items / 2).max(50);
    let to_remove_indices: Vec<usize> = unpinned_text_indices[keep_count..].to_vec();
    let mut removed = Vec::with_capacity(to_remove_indices.len());

    // 从后往前删以保持前方索引稳定
    for idx in to_remove_indices.into_iter().rev() {
        removed.push(items.remove(idx));
    }
    removed
}

/// 切换指定条目的置顶状态（上限 [`MAX_PINNED_ITEMS`] = 3 条）。返回切换后的 `is_pinned`。
///
/// - 置顶时：打上置顶标签并排入置顶区；若超出 3 条上限，在全量列表中按 `PinnedAt`（回退 `CreatedAt`）
///   自动取消最早置顶项并顺滑退回普通区（FIFO 轮替，绝不丢数据）；
/// - 取消置顶时：摘除置顶标签，按条目原本的复制时间（`created_at`）插回普通区对应位置；
///   若时间缺失/无效，或与普通区已有条目时间完全相同（发生顺序冲突），则兜底放入普通区第一条。
pub fn toggle_pin_item(
    items: &mut Vec<ClipboardItem>,
    id: &str,
    now_iso: &str,
) -> Result<bool, &'static str> {
    let pos = items
        .iter()
        .position(|i| i.id == id)
        .ok_or("未找到指定剪贴板条目")?;

    let target_pin = !items[pos].is_pinned;
    if target_pin {
        items[pos].is_pinned = true;
        items[pos].pinned_at = Some(now_iso.to_string());
        sort_pinned_first(items);
        let _ = enforce_pin_limit(items, MAX_PINNED_ITEMS);
    } else {
        let mut unpinned_item = items.remove(pos);
        unpinned_item.is_pinned = false;
        unpinned_item.pinned_at = None;
        sort_pinned_first(items);

        let unpinned_start = items.iter().filter(|i| i.is_pinned).count();
        let insert_idx = compute_unpin_insert_index(items, unpinned_start, &unpinned_item.created_at);
        items.insert(insert_idx, unpinned_item);
    }
    Ok(target_pin)
}

/// 计算取消置顶条目在普通区（`unpinned_start..`）中的目标插入下标。
fn compute_unpin_insert_index(
    items: &[ClipboardItem],
    unpinned_start: usize,
    created_at: &str,
) -> usize {
    let Some(target_ts) = parse_iso8601_epoch_nanos(created_at) else {
        return unpinned_start;
    };

    let unpinned = &items[unpinned_start..];
    // 若普通区存在时间戳完全相同的条目（顺序冲突），直接兜底放到普通区第一条
    if unpinned
        .iter()
        .any(|it| parse_iso8601_epoch_nanos(&it.created_at) == Some(target_ts))
    {
        return unpinned_start;
    }

    // 普通区按时间从新到旧排列：找到第一个严格早于 target_ts 的位置插入；否则放末尾
    for (rel_idx, it) in unpinned.iter().enumerate() {
        if let Some(other_ts) = parse_iso8601_epoch_nanos(&it.created_at)
            && other_ts < target_ts
        {
            return unpinned_start + rel_idx;
        }
    }
    items.len()
}

/// 将指定非置顶文本条目上浮至普通区最顶（手动置顶区下方第 1 位）并刷新 `created_at`。
///
/// - 图片条目、已手动置顶条目或不存在的 ID 均不修改并返回 `false`；
/// - 若目标已在普通区第 1 位，仍刷新 `created_at` 并返回 `true`，确保重启加载与取消置顶归位排序一致。
pub fn promote_unpinned_text_to_top(
    items: &mut Vec<ClipboardItem>,
    id: &str,
    now_iso: &str,
) -> bool {
    let Some(pos) = items.iter().position(|i| i.id == id) else {
        return false;
    };
    if !items[pos].is_text() || items[pos].is_pinned {
        return false;
    }

    let pinned_count = items.iter().filter(|i| i.is_pinned).count();
    items[pos].created_at = now_iso.to_string();
    if pos != pinned_count {
        let item = items.remove(pos);
        items.insert(pinned_count, item);
    }
    true
}

/// 按关键词过滤剪贴板列表：关键词非空时隐藏全部图片，仅对文本执行大小写不敏感子串匹配。
pub fn filter_clipboard_items<'a>(
    items: &'a [ClipboardItem],
    keyword: &str,
) -> Vec<(usize, &'a ClipboardItem)> {
    let trimmed = keyword.trim();
    if trimmed.is_empty() {
        return items.iter().enumerate().collect();
    }
    let needle = trimmed.to_lowercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.is_text()
                && item
                    .content
                    .as_deref()
                    .map(|c| c.to_lowercase().contains(&needle))
                    .unwrap_or(false)
        })
        .collect()
}

/// 序号直选（`1`~`9`）映射至当前可见列表 `0..9` 下标（供常用短语窗使用）。
pub fn quick_pick_index(visible_len: usize, digit_1_to_9: u8) -> Option<usize> {
    if !(1..=9).contains(&digit_1_to_9) {
        return None;
    }
    let idx = usize::from(digit_1_to_9 - 1);
    (idx < visible_len).then_some(idx)
}

/// 计算四阶段图片清理中的阶段 1（天数淘汰）与阶段 2（空间上限折半淘汰）需移除的条目 ID。
pub fn plan_image_cleanup_ids(
    items: &[ClipboardItem],
    now_epoch_secs: i64,
    retention_days: i32,
    max_storage_mb: i32,
) -> Vec<String> {
    let days = if retention_days <= 0 { 15 } else { retention_days } as i64;
    let cutoff = now_epoch_secs - days * 86_400;
    let max_mb = if max_storage_mb <= 0 {
        DEFAULT_IMAGE_MAX_STORAGE_MB
    } else {
        max_storage_mb
    } as i64;
    let max_bytes = max_mb * 1024 * 1024;

    let mut to_remove_ids = Vec::new();
    let mut survivors: Vec<(&ClipboardItem, i64)> = Vec::new();

    // 阶段 1：仅针对非置顶图片执行过期天数淘汰
    for item in items.iter().filter(|i| i.is_image() && !i.is_pinned) {
        let ts = parse_iso8601_epoch_secs(&item.created_at).unwrap_or(now_epoch_secs);
        if ts < cutoff {
            to_remove_ids.push(item.id.clone());
        } else {
            survivors.push((item, ts));
        }
    }

    // 阶段 2：存活非置顶图片总空间超过上限，按时间升序一次性折半 ceil(n/2) 淘汰最旧项
    let total_size: i64 = survivors.iter().map(|(i, _)| i.image_size.max(0)).sum();
    if total_size > max_bytes && !survivors.is_empty() {
        survivors.sort_by_key(|(_, ts)| *ts);
        let half_count = survivors.len().div_ceil(2);
        for (item, _) in survivors.into_iter().take(half_count) {
            to_remove_ids.push(item.id.clone());
        }
    }

    to_remove_ids
}

/// 阶段 4 孤立图片文件判定：未被现存条目引用且修改时间距今满 3 分钟（`180s`）的文件。
pub fn plan_orphan_image_files(
    disk_files: &[(String, i64)],
    referenced_lower_paths: &HashSet<String>,
    now_epoch_secs: i64,
) -> Vec<String> {
    disk_files
        .iter()
        .filter_map(|(path, mtime_epoch_secs)| {
            let key = path.to_ascii_lowercase();
            let is_orphan = !referenced_lower_paths.contains(&key);
            let past_grace = (now_epoch_secs - *mtime_epoch_secs) >= ORPHAN_IMAGE_GRACE_SECS;
            (is_orphan && past_grace).then(|| path.clone())
        })
        .collect()
}

/// 回收站过期条目惰性清理（`DeletedAt < now - retention_days`；`retention_days <= 0` 兜底 `60`）。
pub fn prune_expired_recycle_bin(
    items: &mut Vec<RecycleBinItem>,
    now_epoch_secs: i64,
    retention_days: i32,
) -> bool {
    let days = if retention_days <= 0 {
        DEFAULT_RECYCLE_BIN_RETENTION_DAYS
    } else {
        retention_days
    } as i64;
    let cutoff = now_epoch_secs - days * 86_400;
    let before = items.len();
    items.retain(|item| {
        parse_iso8601_epoch_secs(&item.deleted_at)
            .map(|ts| ts >= cutoff)
            .unwrap_or(true)
    });
    items.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_text(s: &str, ts: &str) -> ClipboardItem {
        ClipboardItem::new_text(s.to_string(), ts.to_string())
    }

    fn mk_img(hash: &str, size: i64, ts: &str) -> ClipboardItem {
        ClipboardItem::new_image(
            format!("images/{hash}.png"),
            format!("thumbnails/{hash}_thumb.png"),
            hash.to_string(),
            size,
            "100×100".to_string(),
            ts.to_string(),
        )
    }

    #[test]
    fn text_dedup_inherits_pin_and_unpinned_inserts_below_pinned_section() {
        let mut items = Vec::new();
        add_clipboard_item(&mut items, mk_text("alpha", "2026-11-26T10:00:00Z"), true, 300);
        let alpha_id = items[0].id.clone();
        toggle_pin_item(&mut items, &alpha_id, "2026-11-26T10:01:00Z").unwrap();

        add_clipboard_item(&mut items, mk_text("beta", "2026-11-26T10:02:00Z"), true, 300);
        assert!(items[0].is_pinned);
        assert_eq!(items[0].content.as_deref(), Some("alpha"));
        assert_eq!(items[1].content.as_deref(), Some("beta"));

        // 再次复制 alpha，旧置顶项被移除但新项继承置顶态与 PinnedAt
        let removed = add_clipboard_item(
            &mut items,
            mk_text("  alpha  ", "2026-11-26T10:05:00Z"),
            true,
            300,
        );
        assert_eq!(removed.len(), 1);
        assert!(items[0].is_pinned);
        assert_eq!(items[0].pinned_at.as_deref(), Some("2026-11-26T10:01:00Z"));
    }

    #[test]
    fn enforces_pin_limit_of_3_with_fifo_rotation_and_halves_unpinned_text() {
        let mut items = Vec::new();
        // 先放 3 条置顶（置顶时间依次递增）
        for i in 0..3 {
            let ts = format!("2026-11-26T10:00:0{i}Z");
            add_clipboard_item(&mut items, mk_text(&format!("pin-{i}"), &ts), true, 100);
            let id = items
                .iter()
                .find(|x| x.content.as_deref() == Some(&format!("pin-{i}")))
                .unwrap()
                .id
                .clone();
            toggle_pin_item(&mut items, &id, &format!("2026-11-26T10:01:0{i}Z")).unwrap();
        }
        assert_eq!(items.iter().filter(|i| i.is_pinned).count(), 3);

        // 第 4 条置顶自动顶替最早置顶的 pin-0（退回普通区不丢数据）
        add_clipboard_item(&mut items, mk_text("pin-3", "2026-11-26T10:00:09Z"), true, 100);
        let fourth_id = items
            .iter()
            .find(|x| x.content.as_deref() == Some("pin-3"))
            .unwrap()
            .id
            .clone();
        assert!(toggle_pin_item(&mut items, &fourth_id, "2026-11-26T10:02:00Z").unwrap());
        let pinned_names: Vec<&str> = items
            .iter()
            .filter(|i| i.is_pinned)
            .filter_map(|i| i.content.as_deref())
            .collect();
        assert_eq!(pinned_names, vec!["pin-3", "pin-2", "pin-1"]);
        // pin-0 仍在列表中且已取消置顶
        let pin0 = items
            .iter()
            .find(|i| i.content.as_deref() == Some("pin-0"))
            .expect("被顶替的 pin-0 不得丢失");
        assert!(!pin0.is_pinned);
        assert!(pin0.pinned_at.is_none());

        add_clipboard_item(&mut items, mk_img("H1", 1024, "2026-11-26T10:00:00Z"), true, 100);
        add_clipboard_item(&mut items, mk_img("H2", 1024, "2026-11-26T10:00:00Z"), true, 100);

        // 再写入 100 条不同非置顶文本（含 pin-0 共 101 条 > 100），应折半保留 50 条
        for i in 0..100 {
            add_clipboard_item(
                &mut items,
                mk_text(&format!("txt-{i}"), "2026-11-26T10:03:00Z"),
                true,
                100,
            );
        }

        let unpinned_text_count = items.iter().filter(|i| i.is_text() && !i.is_pinned).count();
        let pinned_count = items.iter().filter(|i| i.is_pinned).count();
        let img_count = items.iter().filter(|i| i.is_image()).count();
        assert_eq!(unpinned_text_count, 50);
        assert_eq!(pinned_count, 3);
        assert_eq!(img_count, 2);
    }

    #[test]
    fn sort_on_load_demotes_legacy_5_pins_to_3_and_sorts_unpinned_desc() {
        let mut items = Vec::new();
        for i in 0..5 {
            let mut it = mk_text(&format!("old-pin-{i}"), &format!("2026-11-26T09:00:0{i}Z"));
            it.is_pinned = true;
            it.pinned_at = Some(format!("2026-11-26T10:00:0{i}Z"));
            items.push(it);
        }
        items.push(mk_text("u-old", "2026-11-26T08:00:00Z"));
        items.push(mk_text("u-new", "2026-11-26T11:00:00Z"));

        assert!(sort_on_load(&mut items));
        let pinned: Vec<&str> = items
            .iter()
            .filter(|i| i.is_pinned)
            .filter_map(|i| i.content.as_deref())
            .collect();
        assert_eq!(pinned, vec!["old-pin-4", "old-pin-3", "old-pin-2"]);
        let unpinned: Vec<&str> = items
            .iter()
            .filter(|i| !i.is_pinned)
            .filter_map(|i| i.content.as_deref())
            .collect();
        assert_eq!(unpinned, vec!["u-new", "old-pin-1", "old-pin-0", "u-old"]);
    }

    #[test]
    fn clear_unpinned_preserves_pinned_items() {
        let mut items = vec![
            mk_text("p1", "2026-11-26T10:00:00Z"),
            mk_text("u1", "2026-11-26T10:01:00Z"),
            mk_img("IMG", 2048, "2026-11-26T10:02:00Z"),
        ];
        items[0].is_pinned = true;
        let removed = clear_unpinned_items(&mut items);
        assert_eq!(removed.len(), 2);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].content.as_deref(), Some("p1"));
    }

    #[test]
    fn image_cleanup_handles_days_halving_storage_default_100mb_and_orphan_grace_period() {
        let now = parse_iso8601_epoch_secs("2026-11-26T12:00:00Z").unwrap();
        let mut pinned_old = mk_img("PINOLD", 40 * 1024 * 1024, "2026-10-01T00:00:00Z");
        pinned_old.is_pinned = true;

        let expired = mk_img("EXP", 10 * 1024 * 1024, "2026-11-01T00:00:00Z");
        let keep1 = mk_img("K1", 30 * 1024 * 1024, "2026-11-20T00:00:00Z");
        let keep2 = mk_img("K2", 30 * 1024 * 1024, "2026-11-21T00:00:00Z");
        let keep3 = mk_img("K3", 30 * 1024 * 1024, "2026-11-22T00:00:00Z");

        let items = vec![
            pinned_old.clone(),
            expired.clone(),
            keep1.clone(),
            keep2.clone(),
            keep3.clone(),
        ];
        // 上限 50MB：EXP 超 15 天被阶段 1 移除；剩余 K1/K2/K3 共 90MB > 50MB，折半 ceil(3/2)=2 移除 K1、K2
        let remove_ids = plan_image_cleanup_ids(&items, now, 15, 50);
        assert!(remove_ids.contains(&expired.id));
        assert!(remove_ids.contains(&keep1.id));
        assert!(remove_ids.contains(&keep2.id));
        assert!(!remove_ids.contains(&keep3.id));
        assert!(!remove_ids.contains(&pinned_old.id));

        // max_storage_mb <= 0 必须兜底为 100 MB（而非 1 MB），90MB 存活图片不应被误折半
        let fallback_remove = plan_image_cleanup_ids(&items, now, 15, 0);
        assert_eq!(fallback_remove, vec![expired.id.clone()]);

        // 孤立文件 3 分钟宽限期测试
        let mut refs = HashSet::new();
        refs.insert("c:\\data\\used.png".to_string());
        let disk = vec![
            ("C:\\Data\\used.png".to_string(), now - 600),
            ("C:\\Data\\fresh_orphan.png".to_string(), now - 100),
            ("C:\\Data\\stale_orphan.png".to_string(), now - 180),
        ];
        let orphans = plan_orphan_image_files(&disk, &refs, now);
        assert_eq!(orphans, vec!["C:\\Data\\stale_orphan.png".to_string()]);
    }

    #[test]
    fn filter_hides_images_when_keyword_present_and_quick_pick_maps_1_to_9() {
        let items = vec![
            mk_img("IMG1", 1024, "2026-11-26T10:00:00Z"),
            mk_text("Hello WinKit", "2026-11-26T10:01:00Z"),
            mk_text("Rust Native", "2026-11-26T10:02:00Z"),
        ];
        assert_eq!(filter_clipboard_items(&items, "").len(), 3);
        let filtered = filter_clipboard_items(&items, "winkit");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, 1);

        assert_eq!(quick_pick_index(3, 1), Some(0));
        assert_eq!(quick_pick_index(3, 3), Some(2));
        assert_eq!(quick_pick_index(3, 4), None);
        assert_eq!(quick_pick_index(12, 9), Some(8));
        assert_eq!(quick_pick_index(12, 0), None);
    }

    #[test]
    fn unpin_restores_original_created_order_and_falls_back_to_first_on_conflict() {
        let mut items = Vec::new();
        // 按时间先后复制 A -> B -> C（列表顺序：C, B, A）
        add_clipboard_item(&mut items, mk_text("A", "2026-11-27T10:00:00.100+08:00"), true, 300);
        add_clipboard_item(&mut items, mk_text("B", "2026-11-27T10:00:00.500+08:00"), true, 300);
        add_clipboard_item(&mut items, mk_text("C", "2026-11-27T10:00:01.000+08:00"), true, 300);
        let a_id = items.iter().find(|x| x.content.as_deref() == Some("A")).unwrap().id.clone();
        let b_id = items.iter().find(|x| x.content.as_deref() == Some("B")).unwrap().id.clone();

        // 置顶 B 和 A，期间又复制了最新的 D
        toggle_pin_item(&mut items, &b_id, "2026-11-27T10:01:00.000+08:00").unwrap();
        toggle_pin_item(&mut items, &a_id, "2026-11-27T10:02:00.000+08:00").unwrap();
        add_clipboard_item(&mut items, mk_text("D", "2026-11-27T10:03:00.000+08:00"), true, 300);

        fn names(v: &[ClipboardItem]) -> Vec<&str> {
            v.iter().map(|i| i.content.as_deref().unwrap()).collect()
        }
        assert_eq!(names(&items), vec!["A", "B", "D", "C"]);

        // 取消置顶 B -> 放回 C 后面
        toggle_pin_item(&mut items, &b_id, "2026-11-27T10:04:00.000+08:00").unwrap();
        assert_eq!(names(&items), vec!["A", "D", "C", "B"]);

        // 取消置顶 A -> 放回普通区最末尾
        toggle_pin_item(&mut items, &a_id, "2026-11-27T10:05:00.000+08:00").unwrap();
        assert_eq!(names(&items), vec!["D", "C", "B", "A"]);

        // 再把 C 置顶后取消置顶 -> 应精准回到 D 与 B 之间
        let c_id = items.iter().find(|x| x.content.as_deref() == Some("C")).unwrap().id.clone();
        toggle_pin_item(&mut items, &c_id, "2026-11-27T10:06:00.000+08:00").unwrap();
        assert_eq!(names(&items), vec!["C", "D", "B", "A"]);
        toggle_pin_item(&mut items, &c_id, "2026-11-27T10:07:00.000+08:00").unwrap();
        assert_eq!(names(&items), vec!["D", "C", "B", "A"]);

        // 冲突场景：E 与 B 拥有完全相同的 created_at，另有置顶项 D
        let d_id = items.iter().find(|x| x.content.as_deref() == Some("D")).unwrap().id.clone();
        toggle_pin_item(&mut items, &d_id, "2026-11-27T10:08:00.000+08:00").unwrap();
        let mut e_item = mk_text("E", "2026-11-27T10:00:00.500+08:00");
        e_item.is_pinned = true;
        e_item.pinned_at = Some("2026-11-27T10:09:00.000+08:00".to_string());
        let e_id = e_item.id.clone();
        items.insert(0, e_item);
        sort_pinned_first(&mut items);

        // 取消置顶 E：与普通区 B 时间冲突 -> 兜底放到普通区第一条（仍在置顶项 D 下方）
        toggle_pin_item(&mut items, &e_id, "2026-11-27T10:10:00.000+08:00").unwrap();
        assert_eq!(names(&items), vec!["D", "E", "C", "B", "A"]);

        // 时间无效场景：F 的 created_at 为空 -> 兜底放到普通区第一条
        let mut f_item = mk_text("F", "");
        f_item.is_pinned = true;
        f_item.pinned_at = Some("2026-11-27T10:11:00.000+08:00".to_string());
        let f_id = f_item.id.clone();
        items.insert(0, f_item);
        sort_pinned_first(&mut items);
        toggle_pin_item(&mut items, &f_id, "2026-11-27T10:12:00.000+08:00").unwrap();
        assert_eq!(names(&items), vec!["D", "F", "E", "C", "B", "A"]);
    }

    #[test]
    fn promote_unpinned_text_moves_below_pinned_persists_on_reload_and_ignores_images_or_pinned() {
        let mut items = Vec::new();
        add_clipboard_item(&mut items, mk_text("t1", "2026-11-27T10:00:01Z"), true, 100);
        add_clipboard_item(&mut items, mk_img("IMG1", 1024, "2026-11-27T10:00:02Z"), true, 100);
        add_clipboard_item(&mut items, mk_text("t2", "2026-11-27T10:00:03Z"), true, 100);
        add_clipboard_item(&mut items, mk_text("p1", "2026-11-27T10:00:04Z"), true, 100);
        add_clipboard_item(&mut items, mk_text("p2", "2026-11-27T10:00:05Z"), true, 100);

        let p1_id = items.iter().find(|x| x.content.as_deref() == Some("p1")).unwrap().id.clone();
        let p2_id = items.iter().find(|x| x.content.as_deref() == Some("p2")).unwrap().id.clone();
        let t1_id = items.iter().find(|x| x.content.as_deref() == Some("t1")).unwrap().id.clone();
        let img_id = items.iter().find(|x| x.is_image()).unwrap().id.clone();

        toggle_pin_item(&mut items, &p1_id, "2026-11-27T10:01:00Z").unwrap();
        toggle_pin_item(&mut items, &p2_id, "2026-11-27T10:02:00Z").unwrap();

        fn labels(v: &[ClipboardItem]) -> Vec<String> {
            v.iter()
                .map(|i| {
                    if i.is_image() {
                        format!("IMG:{}", i.image_hash.as_deref().unwrap_or(""))
                    } else {
                        i.content.clone().unwrap_or_default()
                    }
                })
                .collect()
        }

        // 初始顺序：置顶区 [p2, p1]，普通区 [t2, IMG1, t1]
        assert_eq!(labels(&items), vec!["p2", "p1", "t2", "IMG:IMG1", "t1"]);

        // 1. 已手动置顶项不触发上浮
        assert!(!promote_unpinned_text_to_top(&mut items, &p1_id, "2026-11-27T10:05:00Z"));
        assert_eq!(labels(&items), vec!["p2", "p1", "t2", "IMG:IMG1", "t1"]);

        // 2. 图片项不触发上浮
        assert!(!promote_unpinned_text_to_top(&mut items, &img_id, "2026-11-27T10:05:01Z"));
        assert_eq!(labels(&items), vec!["p2", "p1", "t2", "IMG:IMG1", "t1"]);

        // 3. 不存在的 ID 返回 false
        assert!(!promote_unpinned_text_to_top(&mut items, "missing-id", "2026-11-27T10:05:02Z"));

        // 4. 普通文本 t1 上浮至普通区第 1 位（置顶区下方），并刷新 created_at
        assert!(promote_unpinned_text_to_top(&mut items, &t1_id, "2026-11-27T10:06:00Z"));
        assert_eq!(labels(&items), vec!["p2", "p1", "t1", "t2", "IMG:IMG1"]);
        assert_eq!(items[2].created_at, "2026-11-27T10:06:00Z");

        // 5. 已在普通区第 1 位的 t1 再次上浮，位置不变且时间刷新
        assert!(promote_unpinned_text_to_top(&mut items, &t1_id, "2026-11-27T10:07:00Z"));
        assert_eq!(labels(&items), vec!["p2", "p1", "t1", "t2", "IMG:IMG1"]);
        assert_eq!(items[2].created_at, "2026-11-27T10:07:00Z");

        // 6. 模拟重启重新加载 sort_on_load，顺序完全保持
        assert!(!sort_on_load(&mut items));
        assert_eq!(labels(&items), vec!["p2", "p1", "t1", "t2", "IMG:IMG1"]);

        // 7. 灌满 100 条旧文本后将最旧一条上浮，再触发折半淘汰时刚用过的旧文本不被误删
        let mut cap_items = Vec::new();
        for i in 0..100 {
            add_clipboard_item(
                &mut cap_items,
                mk_text(&format!("old-{i}"), &format!("2026-11-27T09:00:{:02}Z", i % 60)),
                true,
                100,
            );
        }
        let oldest_id = cap_items.last().unwrap().id.clone();
        let oldest_content = cap_items.last().unwrap().content.clone();
        assert!(promote_unpinned_text_to_top(&mut cap_items, &oldest_id, "2026-11-27T12:00:00Z"));
        add_clipboard_item(&mut cap_items, mk_text("trigger-evict", "2026-11-27T12:01:00Z"), true, 100);
        assert!(
            cap_items.iter().any(|x| x.content == oldest_content),
            "刚上浮到顶部的旧文本不应在折半淘汰中被移除"
        );
    }
}
