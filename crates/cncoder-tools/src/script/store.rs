//! `store` / `load`：脚本跨调用共享数据，**仅在脚本成功时提交**
//!
//! # 语义（对齐 pi `packages/codemode`）
//!
//! pi 的做法是「差量提交」：脚本内 `store(k, v)` 只往 `writes` 里记一笔，
//! 宿主在整个脚本**成功结束后**才把 `writes` 合并进真正的 store。
//! 这带来两个关键性质：
//!
//! 1. **失败不污染**：脚本中途报错 → 写入丢弃，后续调用看不到脏数据。
//! 2. **分支隔离**：会话若回退/分叉，各分支只见自己路径上的写入。
//!
//! 本模块照搬这个语义，分两层：
//!
//! ```text
//! ScriptStore（会话级，挂在 ToolExecutor 上，跨调用共享）
//!   ↑ 仅在脚本成功时提交
//! PendingStore（单次调用内的暂存区，脚本内可见）
//! ```
//!
//! # 为什么值是 JSON 字符串而非 `Dynamic`
//!
//! 与 `bridge.rs` 里 args 用 JSON 字符串的理由一致：rhai 的 `Variant`
//! 被 `private::Sealed` 封闭，无法为自定义类型实现；而 `Dynamic` 本身
//! **不是 `Send`**，无法跨 `spawn_blocking` 的线程边界。
//! 统一存 JSON 字符串，读取时 `parse` 回 `Dynamic`，
//! 既绕开两个限制，也让持久化数据本身是可审计的文本。

use std::collections::HashMap;
use std::sync::Mutex;

use rhai::Dynamic;
use serde_json::Value;

/// 单个值的上限（字节），对齐 pi 的 `MAX_STORE_VALUE_CHARS`
pub const MAX_STORE_VALUE_BYTES: usize = 256 * 1024;

/// 全部值的总上限（字节），对齐 pi 的 `MAX_STORE_TOTAL_CHARS`
pub const MAX_STORE_TOTAL_BYTES: usize = 1024 * 1024;

/// 键的上限：键数无界会导致 HashMap 无限增长
pub const MAX_STORE_KEYS: usize = 256;

/// 键名长度上限
pub const MAX_STORE_KEY_BYTES: usize = 256;

/// 会话级存储：跨 script 调用共享，**仅在脚本成功时**被写入
#[derive(Debug, Default)]
pub struct ScriptStore {
    inner: Mutex<HashMap<String, String>>,
}

impl ScriptStore {
    /// 创建空存储
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// 提交一批写入（`None` 键表示删除，对齐 pi 的 `store(key, undefined)`）
    ///
    /// 由宿主在脚本成功后调用。容量检查在此处做 —— 此时才知道全部写入的规模。
    pub fn commit(&self, writes: HashMap<String, Option<String>>) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .map_err(|_| "store 内部锁已中毒".to_string())?;

        // 先在副本上试算，确认不超限再落地（避免中途失败留下半应用状态）
        let mut next = g.clone();
        for (k, v) in writes {
            match v {
                Some(val) => {
                    next.insert(k, val);
                }
                None => {
                    next.remove(&k);
                }
            }
        }

        check_capacity(&next)?;
        *g = next;
        Ok(())
    }

    /// 读取全部键值（供脚本开始时注入只读快照）
    pub fn snapshot(&self) -> HashMap<String, String> {
        self.inner
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// 当前所有值的总字节数（测试与诊断用）
    pub fn total_bytes(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.values().map(|v| v.len() + 1).sum())
            .unwrap_or(0)
    }

    /// 条目数（测试与诊断用）
    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// 是否为空（测试与诊断用）
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 单次脚本调用内的写入暂存区
///
/// 注入 scope 供脚本读写；对**已有** store 的读取直接透传，
/// 对**新**写入只落在此处，宿主成功后才 `commit`。
#[derive(Debug, Clone)]
pub struct ScriptStoreView {
    /// 本次调用的写入（`None` = 删除）
    writes: std::sync::Arc<Mutex<HashMap<String, Option<String>>>>,
    /// 读取源：本次写入优先，其次是已提交的 store
    reads: HashMap<String, String>,
}

impl ScriptStoreView {
    /// 用已提交的快照 + 本次的写入区构造视图
    pub fn new(committed: HashMap<String, String>) -> Self {
        Self {
            writes: std::sync::Arc::new(Mutex::new(HashMap::new())),
            reads: committed,
        }
    }

    /// 脚本内 `store(key, value)`
    ///
    /// `value_json` 为 `None` 表示删除该键（对齐 pi 的 `store(key, undefined)`）。
    ///
    /// 容量在**写入时**即校验（而非 commit 时），这样脚本能立刻知道
    /// 「写不进去了」并调整，而不是跑完整个脚本才失败。
    pub fn store(
        &self,
        key: &str,
        value_json: Option<String>,
    ) -> Result<(), Box<rhai::EvalAltResult>> {
        if key.is_empty() {
            return Err(rhai_err("store 的键不能为空"));
        }
        if key.len() > MAX_STORE_KEY_BYTES {
            return Err(rhai_err(&format!(
                "store 的键过长（{} 字节，上限 {}）",
                key.len(),
                MAX_STORE_KEY_BYTES
            )));
        }

        // 先预估写入后的规模：已提交部分 + 本次已有写入 + 这一笔
        let pending = self.writes.lock().map_err(|_| rhai_err("store 内部锁已中毒"))?;
        let mut projected = self.reads.clone();
        for (k, v) in pending.iter() {
            match v {
                Some(val) => {
                    projected.insert(k.clone(), val.clone());
                }
                None => {
                    projected.remove(k);
                }
            }
        }
        match &value_json {
            Some(val) => {
                if val.len() > MAX_STORE_VALUE_BYTES {
                    return Err(rhai_err(&format!(
                        "store(\"{}\") 的值 {} 字节，超过单值上限 {}",
                        key,
                        val.len(),
                        MAX_STORE_VALUE_BYTES
                    )));
                }
                projected.insert(key.to_string(), val.clone());
            }
            None => {
                projected.remove(key);
            }
        }
        check_capacity(&projected).map_err(|e| rhai_err(&e))?;

        drop(pending);
        let mut w = self
            .writes
            .lock()
            .map_err(|_| rhai_err("store 内部锁已中毒"))?;
        w.insert(key.to_string(), value_json);
        Ok(())
    }

    /// 脚本内 `load(key)`：返回 JSON 文本；键不存在时返回 `None`
    pub fn load(&self, key: &str) -> Option<String> {
        // 本次写入优先（脚本内应看到自己的写入，语义同内存字典）
        if let Ok(w) = self.writes.lock() {
            match w.get(key) {
                Some(Some(v)) => return Some(v.clone()),
                Some(None) => return None, // 本次已标记删除
                None => {}
            }
        }
        self.reads.get(key).cloned()
    }

    /// 本次调用的写入区（宿主在脚本成功后取走并提交）
    pub fn take_writes(&self) -> HashMap<String, Option<String>> {
        self.writes
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    /// 当前可见的全部键（本次写入优先，`None` 视为已删除）
    pub fn load_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.reads.keys().cloned().collect();
        if let Ok(w) = self.writes.lock() {
            for (k, v) in w.iter() {
                if v.is_none() {
                    keys.retain(|x| x != k);
                } else if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
        }
        keys
    }
}

/// 校验容量（键数 + 单值 + 总量）
fn check_capacity(map: &HashMap<String, String>) -> Result<(), String> {
    if map.len() > MAX_STORE_KEYS {
        return Err(format!(
            "store 条目数超限（{} 条，上限 {}）——用 store(key, null) 删除不用的键",
            map.len(),
            MAX_STORE_KEYS
        ));
    }
    for (k, v) in map {
        if v.len() > MAX_STORE_VALUE_BYTES {
            return Err(format!(
                "store(\"{}\") 的值 {} 字节，超过单值上限 {}",
                k,
                v.len(),
                MAX_STORE_VALUE_BYTES
            ));
        }
    }
    let total: usize = map.values().map(|v| v.len() + 1).sum();
    if total > MAX_STORE_TOTAL_BYTES {
        return Err(format!(
            "store 已满：总大小将达 {} 字节，超过上限 {} ——\
             用 store(key, null) 删除不用的键",
            total, MAX_STORE_TOTAL_BYTES
        ));
    }
    Ok(())
}

/// 构造 rhai 运行时错误
fn rhai_err(msg: &str) -> Box<rhai::EvalAltResult> {
    Box::new(rhai::EvalAltResult::ErrorRuntime(
        msg.to_string().into(),
        rhai::Position::NONE,
    ))
}

/// 把 `Dynamic` 序列化为 JSON 文本（存进 store 的形态）
///
/// 与 `bridge::dynamic_to_string` 的区别：那个是**展示**用途（尽力转字符串），
/// 这个是**存储**用途 —— 必须无损、可回读，故对非 JSON 友好类型直接报错。
pub fn dynamic_to_json(v: &Dynamic) -> Result<String, Box<rhai::EvalAltResult>> {
    // 字符串按 JSON 字符串存，回读时自动还原为字符串
    let val = if v.is_string() {
        Value::String(v.clone().into_string().unwrap_or_default())
    } else {
        rhai_to_json(v)?
    };
    serde_json::to_string(&val)
        .map_err(|e| rhai_err(&format!("store 的值无法序列化为 JSON: {}", e)))
}

/// `Dynamic` → `serde_json::Value`（尽力转换，不支持的类型报错）
///
/// # API 依据（rhai 1.26.1 真实签名，勿凭记忆改）
///
/// - 取值方法是 `as_int()` / `as_float()` / `as_bool()`，返回 `Result<T, &str>`
///   —— **没有** `into_int()` / `into_float()` / `into_bool()`。
/// - `is_array()` / `is_map()` 须配合 `into_typed_array::<T>()`，
///   且前者成功不代表后者一定成功，故仍要 `map_err`。
/// - `rhai::Map` 的键类型是 `SmartString`（rhai 自带的紧凑字符串，
///   为 no_std 兼容），**可直接当字符串用**，无需类型判断。
fn rhai_to_json(v: &Dynamic) -> Result<Value, Box<rhai::EvalAltResult>> {
    if v.is_unit() {
        return Ok(Value::Null);
    }
    if v.is_bool() {
        return Ok(Value::Bool(v.as_bool().unwrap_or(false)));
    }
    if v.is_int() {
        return Ok(Value::from(v.as_int().unwrap_or(0)));
    }
    if v.is_float() {
        // JSON 不支持 NaN/Infinity，转 null
        let f = v.as_float().unwrap_or(0.0);
        return Ok(if f.is_finite() {
            serde_json::Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        });
    }
    if v.is_array() {
        // 【实测】into_typed_array 返回 **Vec\<T\>**，不是 T 本身。
        // 成功时长度恰为 1（rhai 的数组→目标类型的元素转换约定）。
        let arr: Vec<Dynamic> = v
            .clone()
            .into_typed_array::<Dynamic>()
            .map_err(|_| rhai_err("store 的值不是合法数组"))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            out.push(rhai_to_json(&item)?);
        }
        return Ok(Value::Array(out));
    }
    if v.is_map() {
        let maps: Vec<rhai::Map> = v
            .clone()
            .into_typed_array::<rhai::Map>()
            .map_err(|_| rhai_err("store 的值不是合法对象"))?;
        let mut obj = serde_json::Map::new();
        for map in maps {
            for (k, val) in map.into_iter() {
                obj.insert(k.to_string(), rhai_to_json(&val)?);
            }
        }
        return Ok(Value::Object(obj));
    }
    Err(rhai_err(&format!(
        "store 的值类型不可序列化：{}（仅支持字符串/数字/布尔/数组/对象/null）",
        v.type_name()
    )))
}

/// JSON 文本 → `Dynamic`（供 `load` 回读）
pub fn json_to_dynamic(json: &str) -> Result<Dynamic, Box<rhai::EvalAltResult>> {
    let val: Value = serde_json::from_str(json)
        .map_err(|e| rhai_err(&format!("store 中的值无法解析为 JSON: {}", e)))?;
    value_to_dynamic(&val)
}

/// `serde_json::Value` → `Dynamic`
fn value_to_dynamic(v: &Value) -> Result<Dynamic, Box<rhai::EvalAltResult>> {
    Ok(match v {
        Value::Null => Dynamic::from(()),
        Value::Bool(b) => Dynamic::from(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Dynamic::from(i)
            } else if let Some(f) = n.as_f64() {
                Dynamic::from(f)
            } else {
                return Err(rhai_err("store 中的数字无法表示"));
            }
        }
        // 必须 own 住字符串：Dynamic::from(&str) 会借用，'1 逃逸出函数
        Value::String(s) => Dynamic::from(s.as_str().to_string()),
        Value::Array(items) => {
            let arr: Vec<Dynamic> = items
                .iter()
                .map(value_to_dynamic)
                .collect::<Result<Vec<_>, _>>()?;
            Dynamic::from_array(arr)
        }
        Value::Object(obj) => {
            let mut map = rhai::Map::new();
            for (k, val) in obj {
                map.insert(k.into(), value_to_dynamic(val)?);
            }
            Dynamic::from_map(map)
        }
    })
}
