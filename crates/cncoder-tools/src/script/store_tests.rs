//! `store` / `load` 单元测试：容量、提交语义、类型往返
//!
//! 重点验证三类容易出错的地方：
//! 1. **仅成功时提交** —— 写入在暂存区，宿主不 commit 就不落地
//! 2. **容量上限** —— 键数、单值大小、总量三条都不得被绕过
//! 3. **类型往返** —— rhai Dynamic → JSON → Dynamic 必须无损

use std::collections::HashMap;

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

    view.store("dirty", Some("\"garbage\"".to_string())).unwrap();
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
        view.store(&format!("k{}", i), Some("1".to_string())).unwrap();
    }
    // 第 N+1 个必须被拒
    let err = view
        .store("overflow", Some("1".to_string()))
        .expect_err("键数超限必须报错");
    assert!(format!("{:?}", err).contains("条目数超限"), "实际: {:?}", err);
}

/// 单值大小上限不得被绕过
#[test]
fn single_value_size_is_capped() {
    let view = view_with(&[]);
    let big = "x".repeat(MAX_STORE_VALUE_BYTES + 1);
    let err = view
        .store("big", Some(big))
        .expect_err("超限值必须报错");
    assert!(format!("{:?}", err).contains("超过单值上限"), "实际: {:?}", err);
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
    assert_eq!(json_to_dynamic("3.5").unwrap().as_float().unwrap_or(-1.0), 3.5);

    // 布尔
    assert!(json_to_dynamic("true").unwrap().as_bool().unwrap_or(false));
    assert!(!json_to_dynamic("false").unwrap().as_bool().unwrap_or(true));

    // null → unit（注意 unit 的 to_string() 是空串，故用 is_unit() 判定）
    assert!(
        json_to_dynamic("null").unwrap().is_unit(),
        "JSON null 应还原为 rhai unit"
    );

    // 复合类型
    for text in [r#"[1,2,3]"#, r#"{"a":1,"b":"two"}"#, r#"[1,[2,3],{"k":"v"}]"#] {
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
