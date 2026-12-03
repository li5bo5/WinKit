//! T08 端到端双向兼容性集成测试：验证 WinKit v3.0 原地读写 C# v2.11.4 真实 `Data/` 目录夹具后，
//! 输出的 5 套 JSONL 100% 符合 C# `System.Text.Json` 严格 PascalCase、整数枚举 `0`/`1`、显式 `null`
//! 与明文 Unicode 契约，可无损双向回退至 v2.11.4。

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use winkit::domain::clipboard_policy::{
    add_clipboard_item, clear_unpinned_items, prune_expired_recycle_bin, sort_on_load,
    toggle_pin_item,
};
use winkit::domain::model::{
    AppSettings, ClipboardItem, ClipboardItemType, QuickPhraseItem, RecycleBinItem, TodoItem,
    parse_iso8601_epoch_secs,
};
use winkit::domain::todo_policy::{restore_todo_item, toggle_todo_completed};
use winkit::platform::media_crypto::{cleanup_orphan_png_files, safe_delete_item_files};
use winkit::storage::jsonl::{DebouncedJsonLinesStorage, JsonLinesStorage, SettingsStore};
use winkit::storage::paths::AppPaths;

fn create_v2_fixture_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "winkit_v2_compat_e2e_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn full_v2_11_4_data_directory_roundtrip_and_bidirectional_compat() {
    let base = create_v2_fixture_dir();
    let paths = AppPaths::from_base_dir(&base);
    paths.ensure_directories().unwrap();

    // 1. 构造旧版 C# v2.11.4 settings.json（含 UTF-8 BOM）
    let legacy_settings = "\u{feff}{\"TodoIsPinned\":true,\"TodoIsPassThrough\":false,\"TodoExpandedDisplay\":true,\"TrayDoubleClickTodoEnabled\":true,\"RecycleBinRetentionDays\":90,\"TodoWindowLeft\":1520.0,\"TodoWindowTop\":40.0,\"TodoWindowWidth\":280.0,\"TodoWindowHeight\":364.0,\"QuickPhraseEnabled\":true,\"ThemeMode\":\"Dark\",\"WindowOpacity\":80,\"PasteMaxItems\":200,\"PasteEnableTextDeduplication\":true,\"PasteEnableMonitoring\":true,\"PasteRememberScrollPosition\":true,\"ClipboardImageRetentionDays\":30,\"ClipboardImageMaxStorageMB\":200,\"HotkeyTodoTopToggle\":\"Ctrl+D\",\"HotkeyClipboardToggle\":\"Win+V\"}";
    fs::write(paths.legacy_settings_json(), legacy_settings.as_bytes()).unwrap();

    // 2. 构造 C# v2.11.4 带 UTF-8 BOM 的 todos.jsonl（含中文与多行 \r\n）
    let v2_todos = "\u{feff}{\"Id\":\"11111111-1111-4111-8111-111111111111\",\"Title\":\"第一条待办\\r\\n包含换行与中文\",\"CreatedAt\":\"2026-11-20T09:15:30.1234567+08:00\",\"Order\":0}\r\n{\"Id\":\"22222222-2222-4222-8222-222222222222\",\"Title\":\"第二条待办\",\"CreatedAt\":\"2026-11-21T10:00:00+08:00\",\"Order\":1}\r\n";
    fs::write(paths.todos(), v2_todos.as_bytes()).unwrap();

    // 3. 构造 C# v2.11.4 recycle_bin.jsonl（1 条未过期 + 1 条超 90 天过期）
    let v2_recycle = "\u{feff}{\"Id\":\"33333333-3333-4333-8333-333333333333\",\"Title\":\"保留期内的历史待办\",\"CreatedAt\":\"2026-11-01T08:00:00+08:00\",\"DeletedAt\":\"2026-11-25T18:00:00+08:00\"}\r\n{\"Id\":\"44444444-4444-4444-8444-444444444444\",\"Title\":\"已超期历史待办\",\"CreatedAt\":\"2025-01-01T08:00:00+08:00\",\"DeletedAt\":\"2025-02-01T08:00:00+08:00\"}\r\n";
    fs::write(paths.recycle_bin(), v2_recycle.as_bytes()).unwrap();

    // 4. 构造 C# v2.11.4 clipboard.jsonl（整数 Type: 0/1、显式 null、Unicode 乘号 ×、带偏移 ISO-8601）
    let v2_clip = "\u{feff}{\"Id\":\"55555555-5555-4555-8555-555555555555\",\"Type\":0,\"ContentType\":\"Text\",\"Content\":\"置顶中文文本\",\"SourceApp\":null,\"ImagePath\":null,\"ThumbnailPath\":null,\"ImageHash\":null,\"ImageSize\":0,\"ImageResolution\":null,\"CreatedAt\":\"2026-11-26T10:00:00.1234567+08:00\",\"IsPinned\":true,\"PinnedAt\":\"2026-11-26T10:05:00+08:00\"}\r\n{\"Id\":\"66666666-6666-4666-8666-666666666666\",\"Type\":1,\"ContentType\":\"Image\",\"Content\":\"C:\\\\WinKit\\\\Data\\\\clipboard\\\\images\\\\abc.png\",\"SourceApp\":null,\"ImagePath\":\"C:\\\\WinKit\\\\Data\\\\clipboard\\\\images\\\\abc.png\",\"ThumbnailPath\":\"C:\\\\WinKit\\\\Data\\\\clipboard\\\\thumbnails\\\\abc_thumb.png\",\"ImageHash\":\"BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD\",\"ImageSize\":204800,\"ImageResolution\":\"1920×1080\",\"CreatedAt\":\"2026-11-26T11:00:00+08:00\",\"IsPinned\":false,\"PinnedAt\":null}\r\n";
    fs::write(paths.clipboard(), v2_clip.as_bytes()).unwrap();

    // 5. 构造手写 phrases.jsonl（含省略 Id 字段的条目）
    let v2_phrases = "\u{feff}{\"Content\":\"收到，马上处理！\"}\r\n{\"Id\":\"77777777-7777-4777-8777-777777777777\",\"Content\":\"多行短语首行\\r\\n第二行\"}\r\n";
    fs::write(paths.phrases(), v2_phrases.as_bytes()).unwrap();

    // ── 验证 SettingsStore 迁移并保持旧文件不被删除 ──
    let settings_store = SettingsStore::new(paths.settings(), paths.legacy_settings_json());
    let (settings, fault) = settings_store.load();
    assert!(fault.is_none());
    assert!(paths.settings().is_file());
    assert!(paths.legacy_settings_json().is_file());
    assert_eq!(settings.theme_mode, "Dark");
    assert_eq!(settings.window_opacity, 80);
    assert_eq!(settings.clipboard_image_max_storage_mb, 200);

    // 验证写出的 settings.jsonl 严格保留 PascalCase 与全部 20 个兼容字段 + v3 扩展项
    let raw_settings_out = fs::read_to_string(paths.settings()).unwrap();
    let v: serde_json::Value = serde_json::from_str(raw_settings_out.trim()).unwrap();
    let obj = v.as_object().unwrap();
    assert_eq!(obj.len(), 23);
    assert!(obj.contains_key("ClipboardImageMaxStorageMB"));
    assert!(obj.contains_key("HotkeyTodoTopToggle"));
    assert_eq!(obj["QuickPhraseTriggerKey"], "V");
    assert_eq!(obj["WindowOpacity"], 80);
    assert_eq!(obj["ContentFontSize"], 13);
    assert_eq!(obj["PasteMoveToTopOnUse"], true);
    let reparsed_settings: AppSettings = serde_json::from_str(raw_settings_out.trim()).unwrap();
    assert_eq!(reparsed_settings, settings);

    // ── 验证 Todos 读写往返与多行中文明文输出 ──
    let todo_store = DebouncedJsonLinesStorage::<TodoItem>::new(paths.todos(), true);
    let mut todos = todo_store.load().items;
    assert_eq!(todos.len(), 2);
    assert_eq!(todos[0].title, "第一条待办\r\n包含换行与中文");
    assert!(!todos[0].is_completed);
    todos.push(TodoItem {
        id: "88888888-8888-4888-8888-888888888888".into(),
        title: "v3 新增中文待办".into(),
        created_at: "2026-11-27T12:00:00+08:00".into(),
        order: 2,
        is_completed: false,
    });
    todo_store.queue_save(todos.clone(), 300);
    todo_store.flush().unwrap();

    let raw_todos_out = fs::read_to_string(paths.todos()).unwrap();
    assert!(raw_todos_out.contains("v3 新增中文待办"), "中文必须明文直出而非 \\uXXXX 转义");
    assert!(raw_todos_out.contains("\r\n"));

    // ── 验证 RecycleBin 90 天惰性清理与写回 ──
    let recycle_store = JsonLinesStorage::<RecycleBinItem>::new(paths.recycle_bin(), true);
    let mut rec_items = recycle_store.load().items;
    assert_eq!(rec_items.len(), 2);
    let now_ts = parse_iso8601_epoch_secs("2026-11-27T12:00:00+08:00").unwrap();
    assert!(prune_expired_recycle_bin(&mut rec_items, now_ts, settings.recycle_bin_retention_days));
    assert_eq!(rec_items.len(), 1);
    assert_eq!(rec_items[0].title, "保留期内的历史待办");
    recycle_store.save(&rec_items).unwrap();

    // ── 验证 Clipboard 整数枚举 Type: 0/1、显式 null 与置顶继承 ──
    let clip_store = DebouncedJsonLinesStorage::<ClipboardItem>::new(paths.clipboard(), true);
    let mut clips = clip_store.load().items;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].r#type, ClipboardItemType::Text);
    assert_eq!(clips[1].r#type, ClipboardItemType::Image);
    assert_eq!(clips[1].image_resolution.as_deref(), Some("1920×1080"));

    add_clipboard_item(
        &mut clips,
        ClipboardItem::new_text("置顶中文文本".into(), "2026-11-27T12:10:00+08:00".into()),
        true,
        settings.paste_max_items,
    );
    assert!(clips[0].is_pinned, "重复复制置顶文本必须继承置顶态");
    clip_store.save_sync(&clips).unwrap();

    let raw_clip_out = fs::read_to_string(paths.clipboard()).unwrap();
    let clip_lines: Vec<&str> = raw_clip_out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(clip_lines.len(), 2);
    let j0: serde_json::Value = serde_json::from_str(clip_lines[0]).unwrap();
    let j1: serde_json::Value = serde_json::from_str(clip_lines[1]).unwrap();
    assert_eq!(j0["Type"], 0, "Text 必须序列化为整数 0 以兼容 C# enum");
    assert_eq!(j1["Type"], 1, "Image 必须序列化为整数 1 以兼容 C# enum");
    assert!(j0.as_object().unwrap().contains_key("ImagePath"));
    assert!(j0["ImagePath"].is_null(), "可空字段必须显式输出 null");
    assert_eq!(j1["ImageResolution"], "1920×1080");

    // ── 验证 QuickPhrase 缺失 Id 自动补 UUID ──
    let phrase_store = JsonLinesStorage::<QuickPhraseItem>::new(paths.phrases(), false);
    let phrases = phrase_store.load().items;
    assert_eq!(phrases.len(), 2);
    assert_eq!(phrases[0].id.len(), 36);
    assert_eq!(phrases[1].display_text(), "多行短语首行...");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn v3_policies_pin_fifo_3_clear_unpinned_and_todo_restore_roundtrip() {
    let base = create_v2_fixture_dir();
    let paths = AppPaths::from_base_dir(&base);
    paths.ensure_directories().unwrap();

    // 1. 构造含 5 条旧版置顶 + 2 条普通项的 clipboard.jsonl，验证启动自动降级保留最新 3 条置顶且 0 丢失
    let mut initial = Vec::new();
    for i in 1..=5 {
        let mut it = ClipboardItem::new_text(
            format!("旧置顶{i}"),
            format!("2026-11-26T09:0{i}:00+08:00"),
        );
        it.is_pinned = true;
        it.pinned_at = Some(format!("2026-11-26T10:0{i}:00+08:00"));
        initial.push(it);
    }
    initial.push(ClipboardItem::new_text(
        "普通旧".into(),
        "2026-11-26T08:00:00+08:00".into(),
    ));
    initial.push(ClipboardItem::new_text(
        "普通新".into(),
        "2026-11-26T11:00:00+08:00".into(),
    ));

    let clip_store = DebouncedJsonLinesStorage::<ClipboardItem>::new(paths.clipboard(), true);
    clip_store.save_sync(&initial).unwrap();

    let mut loaded = clip_store.load().items;
    assert!(sort_on_load(&mut loaded), "旧版 5 条置顶加载时必须降级至 3 条");
    assert_eq!(loaded.len(), 7, "降级绝不可删除任何历史数据");
    let pinned_titles: Vec<&str> = loaded
        .iter()
        .filter(|i| i.is_pinned)
        .map(|i| i.content.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(pinned_titles, vec!["旧置顶5", "旧置顶4", "旧置顶3"]);

    // 2. 满 3 条置顶后再置顶“普通新”，验证 FIFO 自动顶替最早的“旧置顶3”退回普通区
    let new_pin_id = loaded
        .iter()
        .find(|i| i.content.as_deref() == Some("普通新"))
        .unwrap()
        .id
        .clone();
    assert_eq!(
        toggle_pin_item(&mut loaded, &new_pin_id, "2026-11-26T12:00:00+08:00"),
        Ok(true)
    );
    let pinned_after: Vec<&str> = loaded
        .iter()
        .filter(|i| i.is_pinned)
        .map(|i| i.content.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(pinned_after, vec!["普通新", "旧置顶5", "旧置顶4"]);
    assert!(
        loaded
            .iter()
            .any(|i| !i.is_pinned && i.content.as_deref() == Some("旧置顶3"))
    );

    // 3. 验证“清空剪贴板历史”仅清空普通项，完整保留 3 条置顶
    let removed = clear_unpinned_items(&mut loaded);
    assert_eq!(removed.len(), 4);
    assert_eq!(loaded.len(), 3);
    assert!(loaded.iter().all(|i| i.is_pinned));

    // 4. 验证待办完成沉底 + 回收站还原强制 is_completed = false 插入未完成区末尾与 JSONL 5 字段往返
    let mut todos = vec![
        TodoItem {
            id: "a".into(),
            title: "待办A".into(),
            created_at: "2026-11-26T09:00:00+08:00".into(),
            order: 0,
            is_completed: false,
        },
        TodoItem {
            id: "b".into(),
            title: "待办B".into(),
            created_at: "2026-11-26T09:01:00+08:00".into(),
            order: 1,
            is_completed: false,
        },
    ];
    assert_eq!(toggle_todo_completed(&mut todos, 0), Some(1));
    assert!(todos[1].is_completed);
    let restored_idx = restore_todo_item(
        &mut todos,
        TodoItem {
            id: "c".into(),
            title: "还原待办C".into(),
            created_at: "2026-11-25T09:00:00+08:00".into(),
            order: 99,
            is_completed: true,
        },
    );
    assert_eq!(restored_idx, Some(1));
    assert!(!todos[1].is_completed);
    assert_eq!(
        todos.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
        vec!["待办B", "还原待办C", "待办A"]
    );

    let todo_store = DebouncedJsonLinesStorage::<TodoItem>::new(paths.todos(), true);
    todo_store.save_sync(&todos).unwrap();
    let raw_todos = fs::read_to_string(paths.todos()).unwrap();
    let first_obj: serde_json::Value =
        serde_json::from_str(raw_todos.lines().next().unwrap()).unwrap();
    assert_eq!(first_obj.as_object().unwrap().len(), 5);
    assert_eq!(first_obj["IsCompleted"], false);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn portable_folder_move_preserves_images_and_confines_deletion_to_current_data_dir() {
    let base = create_v2_fixture_dir();
    let paths = AppPaths::from_base_dir(&base);
    paths.ensure_directories().unwrap();

    // 模拟整个绿色版文件夹从 D:\OldDesktop\WinKit 挪到新位置 base：
    // clipboard.jsonl 里仍记录着旧绝对路径，实际图片已随文件夹挪到当前 Data/clipboard/
    let live_img = paths.clipboard_images_dir().join("keep123.png");
    let live_thumb = paths.clipboard_thumbnails_dir().join("keep123_thumb.png");
    let orphan_img = paths.clipboard_images_dir().join("orphan999.png");
    fs::write(&live_img, b"fake_png").unwrap();
    fs::write(&live_thumb, b"fake_thumb").unwrap();
    fs::write(&orphan_img, b"orphan_png").unwrap();

    // 将三个文件的修改时间都拨回 10 分钟前（超过 3 分钟孤立宽限期）
    let ten_min_ago = SystemTime::now() - std::time::Duration::from_secs(600);
    for p in [&live_img, &live_thumb, &orphan_img] {
        let f = fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_times(fs::FileTimes::new().set_modified(ten_min_ago))
            .unwrap();
    }

    let moved_item = ClipboardItem::new_image(
        r"D:\OldDesktop\WinKit\Data\clipboard\images\keep123.png".into(),
        r"D:\OldDesktop\WinKit\Data\clipboard\thumbnails\keep123_thumb.png".into(),
        "ABC".into(),
        8,
        "100×100".into(),
        "2026-11-26T10:00:00+08:00".into(),
    );

    // 1. 孤立文件清理必须保留按文件名匹配的 keep123，仅清理真正无引用的 orphan999
    let deleted = cleanup_orphan_png_files(&paths, std::slice::from_ref(&moved_item));
    assert_eq!(deleted, 1);
    assert!(live_img.is_file(), "搬迁文件夹后现存图片绝不可被当孤立文件误删");
    assert!(live_thumb.is_file(), "搬迁文件夹后现存缩略图绝不可被误删");
    assert!(!orphan_img.exists(), "真正无引用的过期孤立文件应被清理");

    // 2. 删除该记录时，必须精准删除当前 Data/clipboard/ 下的文件，且绝不触碰外部目录同名文件
    let outside_file = base.join("outside_secret.png");
    fs::write(&outside_file, b"do_not_touch").unwrap();
    let tampered = ClipboardItem::new_image(
        outside_file.to_string_lossy().into_owned(),
        String::new(),
        "X".into(),
        12,
        "1×1".into(),
        "2026-11-26T10:00:00+08:00".into(),
    );
    safe_delete_item_files(&paths, &tampered);
    assert!(outside_file.is_file(), "Data/clipboard 之外的文件绝不可被删除");

    safe_delete_item_files(&paths, &moved_item);
    assert!(!live_img.exists());
    assert!(!live_thumb.exists());

    let _ = fs::remove_dir_all(&base);
}
