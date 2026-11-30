use crate::domain::model::TodoItem;

/// 重排待办排序索引为连续 `0..N-1`。
pub fn reindex_orders(items: &mut [TodoItem]) {
    for (idx, item) in items.iter_mut().enumerate() {
        item.order = idx as i32;
    }
}

/// 稳定分区：未完成项在前、已完成项自动沉底，并保持各自内部相对顺序。
pub fn partition_completed_to_bottom(items: &mut Vec<TodoItem>) {
    let mut active = Vec::with_capacity(items.len());
    let mut completed = Vec::new();
    for item in items.drain(..) {
        if item.is_completed {
            completed.push(item);
        } else {
            active.push(item);
        }
    }
    items.extend(active);
    items.extend(completed);
    reindex_orders(items);
}

/// 返回未完成区末尾下标（即首个已完成项位置；若全部未完成则等于 `items.len()`）。
pub fn uncompleted_end_index(items: &[TodoItem]) -> usize {
    items
        .iter()
        .position(|it| it.is_completed)
        .unwrap_or(items.len())
}

/// 切换指定待办的完成态并稳定移动：
/// - 未完成 → 已完成：沉到未完成区下方（已完成区首条）；
/// - 已完成 → 未完成：放回未完成区末尾。
///
/// 返回移动后的新索引。
pub fn toggle_todo_completed(items: &mut Vec<TodoItem>, idx: usize) -> Option<usize> {
    if idx >= items.len() {
        return None;
    }
    let mut item = items.remove(idx);
    item.is_completed = !item.is_completed;
    partition_completed_to_bottom(items);
    let insert_idx = uncompleted_end_index(items);
    items.insert(insert_idx, item);
    reindex_orders(items);
    Some(insert_idx)
}

/// 从回收站还原待办：去重校验 `id`，强制 `is_completed = false` 并插入未完成区末尾，返回插入下标。
pub fn restore_todo_item(items: &mut Vec<TodoItem>, mut todo: TodoItem) -> Option<usize> {
    if items.iter().any(|x| x.id == todo.id) {
        return None;
    }
    todo.is_completed = false;
    let insert_idx = uncompleted_end_index(items);
    items.insert(insert_idx, todo);
    reindex_orders(items);
    Some(insert_idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: &str, title: &str, done: bool) -> TodoItem {
        TodoItem {
            id: id.to_string(),
            title: title.to_string(),
            created_at: "2026-11-30T09:00:00+08:00".to_string(),
            order: 0,
            is_completed: done,
        }
    }

    #[test]
    fn toggle_todo_completed_sinks_below_active_and_restores_to_active_tail() {
        let mut items = vec![
            mk("1", "A", false),
            mk("2", "B", false),
            mk("3", "C", false),
        ];

        // 勾选 A 完成 -> 沉底至末尾
        let new_idx = toggle_todo_completed(&mut items, 0).unwrap();
        assert_eq!(new_idx, 2);
        let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["B", "C", "A"]);
        assert!(items[2].is_completed);

        // 取消勾选 A -> 回到未完成区末尾（仍在 C 后、其他已完成项前）
        let back_idx = toggle_todo_completed(&mut items, 2).unwrap();
        assert_eq!(back_idx, 2);
        assert!(!items[2].is_completed);
        assert_eq!(items[2].order, 2);
    }

    #[test]
    fn restore_todo_inserts_at_uncompleted_tail_and_ignores_duplicate_id() {
        let mut items = vec![
            mk("1", "未完成1", false),
            mk("2", "已完成1", true),
        ];

        let idx = restore_todo_item(&mut items, mk("3", "还原项", true)).unwrap();
        assert_eq!(idx, 1);
        assert!(!items[1].is_completed);
        let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["未完成1", "还原项", "已完成1"]);

        // 重复 ID 忽略
        assert!(restore_todo_item(&mut items, mk("3", "重复项", false)).is_none());
    }
}
