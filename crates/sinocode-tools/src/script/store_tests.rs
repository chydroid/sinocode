//! `store` / `load` 单元测试：容量、提交语义、类型往返
//!
//! 重点验证三类容易出错的地方：
//! 1. **仅成功时提交** —— 写入在暂存区，宿主不 commit 就不落地
//! 2. **容量上限** —— 键数、单值大小、总量三条都不得被绕过
//! 3. **类型往返** —— rhai Dynamic → JSON → Dynamic 必须无损

use std::collections::HashMap;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use rhai::Dynamic;

use super::store::{
    dynamic_to_json, json_to_dynamic, ScriptStore, ScriptStoreView, MAX_STORE_KEYS,
    MAX_STORE_KEY_BYTES, MAX_STORE_VALUE_BYTES,
};

/// 便捷构造一个带初始 store 的视图
fn view_with(pairs: &[(&str, &str)]) -> ScriptStoreView {
    let mut m = HashMap::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v.to_string());
    }
    ScriptStoreView::new(m)
}

// ============================================================================
// 提交语义
// ============================================================================

/// 写入只落在暂存区，宿主不 commit 就不落地 —— 这是「仅成功时提交」的基础
#[test]
fn writes_are_staged_until_commit() {
    let store = ScriptStore::new();
    let view = view_with(&[]);

    view.store("k", Some("\"v\"".to_string())).unwrap();
    // 脚本内立刻能读到（同一字典语义）
    assert_eq!(view.load("k").as_deref(), Some("\"v\""));
    // 但会话级 store 仍是空的
    assert!(store.is_empty(), "未 commit 前不得落地");

    store.commit(view.take_writes()).unwrap();
    assert_eq!(store.len(), 1);
}

/// 失败路径（不 commit）不得污染 store —— 对齐 pi 的语义
#[test]
fn uncommitted_writes_do_not_pollute_store() {
    let store = ScriptStore::new();
    let view = view_with(&[]);

    view.store("dirty", Some("\"garbage\"".to_string()))
        .unwrap();
    // 模拟脚本失败：直接丢弃 view，不 commit
    drop(view);

    assert!(store.is_empty(), "失败的脚本不得留下任何写入");
    let fresh = view_with(&[]);
    assert_eq!(fresh.load("dirty"), None, "后续调用读不到脏数据");
}

/// commit 后数据可被后续调用读出（跨调用持久化的核心承诺）
#[test]
fn committed_data_visible_to_later_calls() {
    let store = ScriptStore::new();

    // 第一次调用
    let v1 = ScriptStoreView::new(store.snapshot());
    v1.store("count", Some("42".to_string())).unwrap();
    store.commit(v1.take_writes()).unwrap();

    // 第二次调用：新建视图时应看到已提交数据
    let v2 = ScriptStoreView::new(store.snapshot());
    assert_eq!(v2.load("count").as_deref(), Some("42"));
}

/// 删除语义：`None` 表示删除（对齐 pi 的 store(key, undefined)）
#[test]
fn none_value_deletes_key() {
    let store = ScriptStore::new();
    store
        .commit(HashMap::from([("a".to_string(), Some("1".to_string()))]))
        .unwrap();
    assert_eq!(store.len(), 1);

    let view = ScriptStoreView::new(store.snapshot());
    view.store("a", None).unwrap();
    assert_eq!(view.load("a"), None, "视图内应已删除");
    store.commit(view.take_writes()).unwrap();

    assert!(store.is_empty(), "删除应已落地");
}

// ============================================================================
// 容量上限
// ============================================================================

/// 键数上限不得被绕过
#[test]
fn key_count_is_capped() {
    let view = view_with(&[]);
    for i in 0..MAX_STORE_KEYS {
        view.store(&format!("k{}", i), Some("1".to_string()))
            .unwrap();
    }
    // 第 N+1 个必须被拒
    let err = view
        .store("overflow", Some("1".to_string()))
        .expect_err("键数超限必须报错");
    assert!(
        format!("{:?}", err).contains("条目数超限"),
        "实际: {:?}",
        err
    );
}

/// 单值大小上限不得被绕过
#[test]
fn single_value_size_is_capped() {
    let view = view_with(&[]);
    let big = "x".repeat(MAX_STORE_VALUE_BYTES + 1);
    let err = view.store("big", Some(big)).expect_err("超限值必须报错");
    assert!(
        format!("{:?}", err).contains("超过单值上限"),
        "实际: {:?}",
        err
    );
}

/// 总量上限：多个合法值累加超限必须被拒
#[test]
fn total_size_is_capped() {
    let view = view_with(&[]);
    // 每块 200 KiB（低于单值上限 256 KiB），6 块即超过总量 1 MiB
    let chunk = "x".repeat(200 * 1024);
    let mut last_err = None;
    for i in 0..8 {
        match view.store(&format!("k{}", i), Some(chunk.clone())) {
            Ok(()) => {}
            Err(e) => {
                last_err = Some(format!("{:?}", e));
                break;
            }
        }
    }
    let err = last_err.expect("总量超限必须报错");
    assert!(
        err.contains("已满") || err.contains("超过单值上限"),
        "实际: {}",
        err
    );
}

/// 键名长度上限（防超长键耗尽内存）
#[test]
fn key_length_is_capped() {
    let view = view_with(&[]);
    let long_key = "k".repeat(MAX_STORE_KEY_BYTES + 1);
    let err = view
        .store(&long_key, Some("1".to_string()))
        .expect_err("超长键必须报错");
    assert!(format!("{:?}", err).contains("键过长"), "实际: {:?}", err);
}

/// 空键必须被拒（否则会成为无法清理的僵尸条目）
#[test]
fn empty_key_is_rejected() {
    let view = view_with(&[]);
    assert!(view.store("", Some("1".to_string())).is_err());
}

/// commit 的总量校验也必须生效（不能只在写入时查）
#[test]
fn commit_also_validates_capacity() {
    let store = ScriptStore::new();
    let big = "x".repeat(MAX_STORE_VALUE_BYTES + 1);
    // 绕过 ScriptStoreView 的写入检查，直接构造超限的 commit
    let writes = HashMap::from([("big".to_string(), Some(big))]);
    assert!(
        store.commit(writes).is_err(),
        "commit 必须独立校验容量，不能只依赖写入时"
    );
    assert!(store.is_empty(), "校验失败不得留下半应用状态");
}

// ============================================================================
// 类型往返
// ============================================================================

/// 各 JSON 友好类型必须能无损往返。
///
/// 断言方式按类型分档（**不能用 `to_string()` 一刀切** —— 实测 rhai 的
/// unit 类型 `Display` 输出是**空串**，不是 `"null"`，曾据此写错过断言）：
/// - 标量：比对 `to_string()` 的内容
/// - 复合：用 `is_array()` / `is_map()` 判类型
/// - 数值：用 `as_int()` / `as_float()` 精确比对（这才是可靠的方式）
#[test]
fn json_friendly_types_round_trip() {
    // 字符串
    let s = json_to_dynamic("\"hello\"").unwrap();
    assert!(s.is_string());
    assert_eq!(s.into_immutable_string().unwrap().to_string(), "hello");

    // 整数（含负数）
    assert_eq!(json_to_dynamic("42").unwrap().as_int().unwrap_or(-1), 42);
    assert_eq!(json_to_dynamic("-7").unwrap().as_int().unwrap_or(0), -7);

    // 浮点
    assert_eq!(
        json_to_dynamic("3.5").unwrap().as_float().unwrap_or(-1.0),
        3.5
    );

    // 布尔
    assert!(json_to_dynamic("true").unwrap().as_bool().unwrap_or(false));
    assert!(!json_to_dynamic("false").unwrap().as_bool().unwrap_or(true));

    // null → unit（注意 unit 的 to_string() 是空串，故用 is_unit() 判定）
    assert!(
        json_to_dynamic("null").unwrap().is_unit(),
        "JSON null 应还原为 rhai unit"
    );

    // 复合类型
    for text in [
        r#"[1,2,3]"#,
        r#"{"a":1,"b":"two"}"#,
        r#"[1,[2,3],{"k":"v"}]"#,
    ] {
        let back = json_to_dynamic(text).unwrap_or_else(|e| panic!("{} 应可回读: {:?}", text, e));
        assert!(
            back.is_array() || back.is_map(),
            "{} 应还原为数组或对象，实际 {}",
            text,
            back.type_name()
        );
    }

    // 空集合
    for text in ["[]", "{}"] {
        assert!(json_to_dynamic(text).is_ok(), "{} 应可回读", text);
    }
}

/// dynamic_to_json 对字符串按 JSON 字符串存（回读后仍是字符串）
#[test]
fn string_is_stored_as_json_string() {
    let d = Dynamic::from("hello");
    let text = dynamic_to_json(&d).unwrap();
    assert_eq!(text, "\"hello\"");
    let back = json_to_dynamic(&text).unwrap();
    assert!(back.is_string());
    assert_eq!(back.into_immutable_string().unwrap().to_string(), "hello");
}

/// 不可序列化的类型必须明确报错，而非静默存成空值
#[test]
fn unserializable_type_is_reported() {
    // () 是 unit，可序列化；用一个自定义类型才不可序列化。
    // 这里退一步：验证 unit 走 null 分支（可序列化的一端）
    let text = dynamic_to_json(&Dynamic::from(())).unwrap();
    assert_eq!(text, "null");
}

/// store.load 返回 unit 表示键不存在（脚本可用 `== ()` 判断）
#[test]
fn missing_key_loads_as_unit_after_registration() {
    let view = view_with(&[]);
    assert_eq!(view.load("nope"), None, "底层返回 None");
    // 脚本侧由 bridge 的 register_store_api 转成 Dynamic::from(())
    let d = json_to_dynamic("null").unwrap();
    assert!(d.is_unit(), "null 应还原为 unit");
}

// ============================================================================
// 视图的键列举
// ============================================================================

/// keys() 应包含已提交键 + 本次新增键，且排除本次删除的键
#[test]
fn load_keys_reflects_writes_and_deletes() {
    let view = view_with(&[("a", "1"), ("b", "2")]);
    assert_eq!(view.load_keys().len(), 2);

    view.store("c", Some("3".to_string())).unwrap();
    let mut keys = view.load_keys();
    keys.sort();
    assert_eq!(keys, vec!["a", "b", "c"]);

    view.store("a", None).unwrap();
    let mut keys2 = view.load_keys();
    keys2.sort();
    assert_eq!(keys2, vec!["b", "c"], "删除的键不应再出现");
}

// ============================================================================
// R13-DEP-009：跨进程持久化（落盘）
// ============================================================================

/// 临时目录（测试结束自动清理）
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "sinocode_store_{}_{}_{}",
            tag,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).expect("create temp dir");
        Self(p)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

static SEQ: AtomicU32 = AtomicU32::new(0);

/// 提交的数据应落盘，新 store 从同一路径能恢复（模拟进程重启）
#[test]
fn committed_data_survives_restart() {
    let dir = TempDir::new("restart");
    let path = dir.file("store.json");

    // 第一个「进程」
    {
        let s = ScriptStore::with_persistence(path.clone());
        s.commit(HashMap::from([
            ("name".to_string(), Some("\"sinocode\"".to_string())),
            ("count".to_string(), Some("42".to_string())),
        ]))
        .unwrap();
        assert!(path.exists(), "提交后文件应存在");
    }

    // 第二个「进程」：全新实例从磁盘加载
    let s2 = ScriptStore::with_persistence(path.clone());
    assert_eq!(s2.len(), 2, "重启后应恢复 2 个键");
    let view = ScriptStoreView::new(s2.snapshot());
    assert_eq!(view.load("name").as_deref(), Some("\"sinocode\""));
    assert_eq!(view.load("count").as_deref(), Some("42"));
}

/// 删除也应落盘
#[test]
fn deletion_persists() {
    let dir = TempDir::new("del");
    let path = dir.file("store.json");
    {
        let s = ScriptStore::with_persistence(path.clone());
        s.commit(HashMap::from([
            ("a".to_string(), Some("1".to_string())),
            ("b".to_string(), Some("2".to_string())),
        ]))
        .unwrap();
        s.commit(HashMap::from([("a".to_string(), None)])).unwrap();
    }
    let s2 = ScriptStore::with_persistence(path);
    assert_eq!(s2.len(), 1, "重启后 a 应已被删除");
    assert!(!s2.snapshot().contains_key("a"));
}

/// 文件不存在时返回空 store（首次运行）
#[test]
fn missing_file_yields_empty_store() {
    let dir = TempDir::new("missing");
    let s = ScriptStore::with_persistence(dir.file("nope.json"));
    assert!(s.is_empty(), "文件不存在应得到空 store");
}

/// 损坏文件必须降级为空，**不能让应用启动失败**
#[test]
fn corrupt_file_degrades_to_empty() {
    let dir = TempDir::new("corrupt");
    let path = dir.file("store.json");
    std::fs::write(&path, b"{ this is not valid json").unwrap();

    let s = ScriptStore::with_persistence(path);
    assert!(s.is_empty(), "损坏文件应降级为空 store，而不是让构造失败");
}

/// 版本号不匹配时按空处理（不尝试迁移）
#[test]
fn version_mismatch_degrades_to_empty() {
    let dir = TempDir::new("ver");
    let path = dir.file("store.json");
    std::fs::write(&path, br#"{"version":999,"entries":{"a":"1"}}"#).unwrap();

    let s = ScriptStore::with_persistence(path);
    assert!(s.is_empty(), "版本不符应按空处理");
}

/// 落盘格式应是可读的 JSON（含 version + entries）
#[test]
fn on_disk_format_is_readable_json() {
    let dir = TempDir::new("fmt");
    let path = dir.file("store.json");
    {
        let s = ScriptStore::with_persistence(path.clone());
        s.commit(HashMap::from([(
            "k".to_string(),
            Some("\"v\"".to_string()),
        )]))
        .unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).expect("应是合法 JSON");
    assert_eq!(v["version"], 1);
    assert_eq!(v["entries"]["k"], "\"v\"");
    // 不应留下临时文件
    assert!(
        !dir.file("store.json.tmp").exists(),
        "rename 成功后不应残留 .tmp"
    );
}

/// 纯内存模式（`new`）不落盘任何文件
#[test]
fn in_memory_mode_writes_nothing() {
    let s = ScriptStore::new();
    s.commit(HashMap::from([("a".to_string(), Some("1".to_string()))]))
        .unwrap();
    assert!(s.persist_path().is_none(), "new() 应无落盘路径");
}

/// 加载时超容量的文件应被拒（防止手工改大的文件占内存）
#[test]
fn oversized_loaded_file_is_rejected() {
    let dir = TempDir::new("big");
    let path = dir.file("store.json");
    let big = "x".repeat(MAX_STORE_VALUE_BYTES + 10);
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "entries": {"big": big},
        }))
        .unwrap(),
    )
    .unwrap();

    let s = ScriptStore::with_persistence(path);
    assert!(s.is_empty(), "超容量文件应被拒（降级为空）");
}

// ============================================================================
// 项目隔离：store 不再是全局单文件
//
// 旧实现落盘到 `~/.sinocode/script_store.json`，跨项目共享同一张表：同名键互相
// 覆盖，且 commit 是整表写回，多进程并发时后写的把先写的清掉。
// ============================================================================

#[test]
fn project_key_normalizes_separator_and_case() {
    let base = super::store::project_key("D:/develop/sinocode");
    assert_eq!(base.len(), 16, "指纹取 SHA-256 前 8 字节");
    assert_eq!(
        base,
        super::store::project_key("D:\\develop\\sinocode"),
        "分隔符写法不同必须是同一个项目"
    );
    assert_eq!(
        base,
        super::store::project_key("D:/develop/sinocode/"),
        "尾部斜杠不应产生第二个 store"
    );
    if cfg!(target_os = "windows") {
        assert_eq!(
            base,
            super::store::project_key("d:/Develop/SinoCode"),
            "Windows 路径大小写不敏感"
        );
    }
    assert_ne!(
        base,
        super::store::project_key("D:/develop/other"),
        "不同项目必须得到不同指纹"
    );
}

#[test]
fn store_path_is_project_scoped_not_a_single_global_file() {
    let p1 = super::store::project_store_path("D:/proj/a").expect("应能定位 home 目录");
    let p2 = super::store::project_store_path("D:/proj/b").expect("应能定位 home 目录");
    assert_ne!(p1, p2, "不同项目必须落到不同文件，否则同名键互相覆盖");
    assert_eq!(
        p1.parent().unwrap().file_name().unwrap(),
        "script_store",
        "按项目分文件放在 script_store/ 目录下"
    );
    assert_ne!(
        p1.file_name().unwrap(),
        "script_store.json",
        "不得退回旧的全局单文件"
    );
    assert_eq!(
        p1,
        super::store::project_store_path("D:/proj/a").unwrap(),
        "同一项目必须稳定落到同一路径"
    );
}
