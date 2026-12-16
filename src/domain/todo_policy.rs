use crate::domain::model::TodoItem;

pub fn reindex_orders(items: &mut [TodoItem]) {
    for (idx, item) in items.iter_mut().enumerate() {
        item.order = idx as i32;
    }
}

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

pub fn uncompleted_end_index(items: &[TodoItem]) -> usize {
    items
        .iter()
        .position(|it| it.is_completed)
        .unwrap_or(items.len())
}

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

        let new_idx = toggle_todo_completed(&mut items, 0).unwrap();
        assert_eq!(new_idx, 2);
        let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["B", "C", "A"]);
        assert!(items[2].is_completed);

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

        assert!(restore_todo_item(&mut items, mk("3", "重复项", false)).is_none());
    }
}
