//! =============================================================================
//! Provider 配置编排层（v1.0.442 新增）
//! =============================================================================
//!
//! # 为什么要有这一层
//!
//! 此前 provider 的增删改逻辑全部内嵌在 `gui/src-tauri/src/lib.rs` 的 Tauri
//! command 里（`save_provider` / `remove_custom_provider` / `reorder_providers`）。
//! 后果是**只装 CLI 的用户无法配置任何大模型** —— CLI 侧一条创建
//! `[[general.providers]]` 的路径都没有，只能改 `default_provider` 这个标量，
//! 而它指向的条目根本不存在。用户诉求：CLI 必须能独立完成 provider 配置。
//!
//! 两条可行路线：
//! 1. 在 CLI 侧重新实现一遍增删改 —— 逻辑漂移，GUI 的 6 处历史 bugfix
//!    （模型列表清洗、api_keys 大小写、重命名迁移等）要维护两遍，必然走偏。
//! 2. **把纯数据变换抽到这里，GUI 与 CLI 共用**（本模块采取的方案）。
//!
//! # 设计约束
//!
//! 本模块是**纯函数**，签名里不含 Tauri / tokio / AppState，因此 GUI 后端与
//! CLI 都能直接调用。编排逻辑从 `lib.rs` 逐行迁移而来，行为保持一致 ——
//! GUI 侧改造后仍是薄封装，行为不变，但从此两边共享同一份修复。
//!
//! 调用方负责读写 `SinoCodeConfig` 并落盘（本模块不碰文件 I/O）。

use crate::config::{ApiKeyValues, GeneralConfig, ProviderEntry, AUTO_MODEL_SELECT};
use std::collections::HashMap;

// =============================================================================
// 请求 / 响应类型
// =============================================================================

/// 新增或更新一个 provider 条目的请求
#[derive(Debug, Clone, Default)]
pub struct ProviderUpsertRequest {
    /// provider 名称（唯一标识）
    pub name: String,
    /// 编辑场景下的原名称；非空且与 `name` 不同表示「重命名」
    pub original_name: Option<String>,
    /// provider 类型（openai / anthropic / custom / …）
    pub provider_type: String,
    /// 默认模型；空则取清洗后列表的第一个
    pub model: String,
    /// 可用模型列表（会被清洗：去空 / 去 AUTO_MODEL_SELECT / 去重）
    pub available_models: Vec<String>,
    /// API 基础 URL；空白视为 None
    pub base_url: String,
    /// API Key 环境变量名
    ///
    /// - `Some("非空")` → 设置该字段，并**清除同名明文 key**（避免两种方式混淆）
    /// - `Some("")`     → 显式清空该字段，保留明文 key
    /// - `None`         → 不动已有值（GUI 编辑时用 None 表示"用户没改这一项"）
    pub api_key_env: Option<String>,
    /// 追加的环境变量名（key 池的第 2..N 把从这里取）
    ///
    /// 与 [Self::api_key_env] 同样的三态语义：`None` = 不动已有值，
    /// `Some(_)` = 整体替换（`Some(vec![])` 清空）。顺序即优先级，
    /// [ProviderEntry::api_key_env] 永远排在最前。
    pub api_key_envs: Option<Vec<String>>,
    /// 明文 API Key；仅非空时写入 `[api_keys]`
    ///
    /// 调用方负责决定是否收集明文（CLI 默认走 `api_key_env`，不落盘明文）。
    /// 单把 key 的历史调用方继续用它；多把 key 用 [Self::api_keys]。
    pub api_key: Option<String>,
    /// 明文 API Key 池（按优先级排序）；非空时整体覆盖该 provider 的明文 key
    ///
    /// 给了非空值时优先于 [Self::api_key]。两者都为空/None 时**不改动已有明文 key**
    /// —— GUI 展示的是掩码，保存时不能因为「用户没重新填」就把真 key 清掉。
    pub api_keys: Option<Vec<String>>,
    /// 是否把该 provider 设为默认（GUI 保存时恒 true）
    pub set_as_default: bool,
}

/// upsert 的实际结果，供调用方回显
#[derive(Debug, Clone, Default)]
pub struct ProviderUpsertOutcome {
    /// true = 新建，false = 更新已有
    pub created: bool,
    /// 实际生效的 provider 名称（重命名后为新名）
    pub name: String,
    /// 重命名前的旧名称（仅重命名时为 Some）
    pub renamed_from: Option<String>,
    /// 因设了 api_key_env 而被清除的明文 key（仅清除时为 true）
    pub plaintext_key_cleared: bool,
}

// =============================================================================
// 校验与清洗
// =============================================================================

/// 校验 provider 名称
///
/// 拒绝路径分隔符与 `..` —— 名称会成为 `[api_keys]` 的键，
/// 含分隔符会让配置语义混乱（含 `/` 时还会与 TOML 表名冲突）。
pub fn validate_provider_name(name: &str) -> Result<(), String> {
    let t = name.trim();
    if t.is_empty() {
        return Err("提供商名称不能为空".to_string());
    }
    if t.contains('/') || t.contains('\\') {
        return Err(format!("提供商名称不能包含路径分隔符（/ 或 \\）：{}", t));
    }
    if t.contains("..") {
        return Err(format!("提供商名称不能包含 ..：{}", t));
    }
    Ok(())
}

/// 清洗模型列表：去空白、去 AUTO_MODEL_SELECT 标记、保序去重
///
/// AUTO_MODEL_SELECT 是内部路由哨兵（见 `config.rs` 的 sanitize 逻辑），
/// 落进 `available_models` 会让用户配置里出现看不懂的值。
pub fn sanitize_model_list(models: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(models.len());
    for m in models {
        let m = m.trim();
        if m.is_empty() || m == AUTO_MODEL_SELECT {
            continue;
        }
        if !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
    }
    out
}

/// 清洗「同一目录里同时登记了带本提供商前缀与裸名」的重复模型。
///
/// 历史版本把设置页的限定值原样写进了 `available_models`，实测 magpie 目录
/// 同时存在 `workbuddy-ai/gpt-6.2-sol` 与 `magpie/workbuddy-ai/gpt-6.2-sol`。
/// 两条都算「已登记」，路由的整串认领会把带前缀的那条当成模型真名发给网关
/// （404），下一轮归一后又变回裸名，制造一次真实的「模型已切换」。
///
/// 口径：**只有剥前缀后的名字也在同一目录里时才删除带前缀条目**。若目录里
/// 只有带前缀形态，它可能是模型身份的一部分（0.5折 的 `magpie/dots3/...`），
/// 不能凭前缀猜测删除。
pub fn sanitize_available_models(provider_name: &str, models: &[String]) -> Vec<String> {
    let cleaned = sanitize_model_list(models);
    let own_prefix = format!("{}/", provider_name.trim());
    if own_prefix.len() <= 1 {
        return cleaned;
    }
    cleaned
        .iter()
        .filter(|model| {
            let mut cur = model.as_str();
            while let Some(bare) = cur.strip_prefix(&own_prefix) {
                if bare.is_empty() {
                    break;
                }
                if cleaned.iter().any(|candidate| candidate == bare) {
                    return false;
                }
                cur = bare;
            }
            true
        })
        .cloned()
        .collect()
}

/// 把存量坏数据的 default_model 归一到提供商目录真名（v1.0.557）。
///
/// 历史版本曾把 `provider/` 限定值再包一层提供商前缀写进 ProviderEntry.model
/// （实测 magpie 存过 `magpie/magpie/auto/hy4free`，目录真名 `auto/hy4free`）。
/// 这种值整串不在目录里，而 is_model_available 的「default_model 恒可用」条款
/// （R14-FIX-003）会让它**自我认领**：route() 直接把坏值当 wire 名发 API，
/// 默认兜底也原样放行，「模型已切换」提示在坏值与剥好前缀的选定名之间反复
/// 横跳（实测每个迭代交替刷屏）。
///
/// 口径：模型值整串已在目录 → 原样（含 0.5折 `magpie/dots3/…` 这类自样式
/// 前缀即模型身份的合法形态）；否则逐层剥 `{provider_name}/` 前缀（可多层），
/// 剥到目录成员为止；剥穿仍不在目录 → 原样返回（保持旧语义，调用方按
/// 不可用处理）。目录为空时不剥（available_models 空语义是「来者不拒」，
/// 没有比对基准）。
pub fn normalize_entry_model(provider_name: &str, model: &str, catalog: &[String]) -> String {
    let model = model.trim();
    if model.is_empty() || catalog.is_empty() || catalog.iter().any(|m| m == model) {
        return model.to_string();
    }
    let own_prefix = format!("{}/", provider_name.trim());
    if own_prefix.len() <= 1 {
        return model.to_string();
    }
    let mut cur = model;
    while let Some(bare) = cur.strip_prefix(&own_prefix) {
        if bare.is_empty() {
            break;
        }
        if catalog.iter().any(|m| m == bare) {
            return bare.to_string();
        }
        cur = bare;
    }
    model.to_string()
}

/// 解析最终生效的默认模型，并保证它在 available_models 里
///
/// 返回 `(default_model, models)`。models 为空时报错 —— 一个模型都没有的
/// provider 根本无法使用。
pub fn resolve_default_model(
    model: &str,
    available_models: &[String],
) -> Result<(String, Vec<String>), String> {
    let mut models = sanitize_model_list(available_models);
    if models.is_empty() {
        return Err("请至少添加一个模型".to_string());
    }
    let requested = model.trim();
    let default_model = if !requested.is_empty() && requested != AUTO_MODEL_SELECT {
        requested.to_string()
    } else {
        models[0].clone()
    };
    if !models.contains(&default_model) {
        models.push(default_model.clone());
    }
    Ok((default_model, models))
}

/// 清洗环境变量名列表：去首尾空白、去空、保序去重
///
/// 大小写不敏感去重 —— 环境变量名在 Windows 上本就不区分大小写，写成
/// `["OPENAI_API_KEY", "openai_api_key"]` 只是同一把 key 的重复声明。
/// 保留首次出现的那个写法，因为它是用户自己写的、要在 UI 里回显的。
pub fn sanitize_env_names(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(name))
        {
            out.push(name.to_string());
        }
    }
    out
}

// =============================================================================
// 编排：新增 / 更新
// =============================================================================

/// 校验并新增或更新一个 provider 条目（不落盘，由调用方 save）
///
/// 迁移自 `gui/src-tauri/src/lib.rs` 的 `save_provider`，**行为保持一致**。
/// 定位顺序是这套逻辑的关键（v1.0.318 修过 bug）：
/// 1. 先按 `name` 匹配 → 覆盖「编辑但不改名字」这个最常见场景
/// 2. `name` 找不到但有 `original_name` → 按 `original_name` 匹配 → 编辑改名字
/// 3. 都找不到 → 全新增
///
/// 直接对 `providers` / `api_keys` / `default_provider` / `default_model` 就地修改，
/// 不返回值 —— 调用方随后自行 save。
///
/// 凭据字段的语义是**三态**的（`None` = 不动、`Some(空)` = 清空、`Some(非空)` = 覆盖），
/// 这是为了能安全落盘：GUI 编辑对话框回显的是掩码，保存时必须能区分
/// 「用户重新填了」与「用户没碰这一项」，否则一次普通的保存就会把真 key 写成掩码。
pub fn upsert_provider(
    providers: &mut Vec<ProviderEntry>,
    api_keys: &mut HashMap<String, ApiKeyValues>,
    default_provider: &mut String,
    default_model: &mut String,
    req: ProviderUpsertRequest,
) -> Result<ProviderUpsertOutcome, String> {
    let name = req.name.trim().to_string();
    validate_provider_name(&name)?;

    let (resolved_model, models) = resolve_default_model(&req.model, &req.available_models)?;
    let models = sanitize_available_models(&name, &models);
    let resolved_model = normalize_entry_model(&name, &resolved_model, &models);
    let base_url = {
        let b = req.base_url.trim();
        if b.is_empty() {
            None
        } else {
            Some(b.to_string())
        }
    };

    // 三段式定位（见本函数文档）
    let raw_original = req
        .original_name
        .as_deref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (target_index, rename_from) = {
        if let Some(pos) = providers.iter().position(|p| p.name == name) {
            (Some(pos), None)
        } else if let Some(orig) = &raw_original {
            let Some(pos) = providers.iter().position(|p| p.name == *orig) else {
                return Err(format!("要编辑的提供商 '{}' 不存在", orig));
            };
            (Some(pos), Some(orig.clone()))
        } else {
            (None, None)
        }
    };

    let mut plaintext_key_cleared = false;

    // 重命名：迁移 api_keys 与 default_provider
    //
    // v1.0.375：api_keys 键统一用小写。这里同时尝试小写键与原始大小写键 ——
    // 后者是历史兜底，早期版本曾用原始大小写存 key，只查小写会导致迁移后丢 key。
    if let Some(orig) = &rename_from {
        let orig_lower = orig.to_lowercase();
        let new_lower = name.to_lowercase();
        if let Some(key) = api_keys.remove(&orig_lower) {
            api_keys.insert(new_lower, key);
        } else if let Some(key) = api_keys.remove(orig) {
            api_keys.insert(new_lower, key);
        }
        if *default_provider == *orig {
            *default_provider = name.clone();
        }
    }

    match target_index {
        Some(i) => {
            let entry = &mut providers[i];
            if rename_from.is_some() {
                entry.name = name.clone();
            }
            entry.provider_type = req.provider_type.clone();
            entry.model = resolved_model.clone();
            entry.available_models = models;
            entry.base_url = base_url;
            // None = 用户没改这一项，保持原值；Some("") = 显式清空
            // 环境变量名池同理：Some(vec) 整体替换，None 不动
            let mut env_declared = false;
            if let Some(env_val) = req.api_key_env.as_ref() {
                let trimmed = env_val.trim();
                entry.api_key_env = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                env_declared = !trimmed.is_empty();
            }
            if let Some(envs) = req.api_key_envs.as_ref() {
                let cleaned = sanitize_env_names(envs);
                env_declared = env_declared || !cleaned.is_empty();
                entry.api_key_envs = cleaned;
            }
            // 走环境变量了就清掉同名明文，避免"两份 key 且可能不一致"的困惑
            if env_declared {
                plaintext_key_cleared = api_keys.remove(&name.to_lowercase()).is_some();
            }
        }
        None => {
            let api_key_envs = req
                .api_key_envs
                .as_deref()
                .map(sanitize_env_names)
                .unwrap_or_default();
            let api_key_env = req
                .api_key_env
                .as_deref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            // 新建时同样遵守「env 与明文互斥」：env 名占了位就不留明文槽位的余地
            if api_key_env.is_some() || !api_key_envs.is_empty() {
                plaintext_key_cleared = api_keys.remove(&name.to_lowercase()).is_some();
            }
            providers.push(ProviderEntry {
                name: name.clone(),
                provider_type: req.provider_type,
                // GUI 的自定义提供商仍走默认映射（OpenAI 兼容）；显式协议
                // 声明目前只在 config.toml 手写
                api: None,
                model: resolved_model.clone(),
                available_models: models,
                api_key_env,
                api_key_envs,
                base_url,
                secret_key_env: None,
                send_stream_options: false,
                cache_ttl: None,
                cache_routing_key: None,
                extra_body: None,
                adapter_profile: None,
                compat: Default::default(),
            });
        }
    }

    // 明文 key 池（键名统一小写，与 v1.0.375 起的行为一致）
    //
    // `api_keys`（多把）优先于 `api_key`（单把）—— 后者是历史调用方与 GUI 单 key
    // 输入框仍在用的入口，两者语义相同，只是把数不同。空/None 一律**不改动已有值**：
    // GUI 里展示的是掩码，用户没重新填 key 时不能把真 key 清掉。
    let pool = match (req.api_keys.as_ref(), req.api_key.as_ref()) {
        (Some(pool), _) if pool.iter().any(|k| !k.trim().is_empty()) => Some(pool.clone()),
        (_, Some(single)) if !single.trim().is_empty() => Some(vec![single.clone()]),
        _ => None,
    };
    if let Some(values) = pool.as_deref().and_then(ApiKeyValues::from_keys) {
        api_keys.insert(name.to_lowercase(), values);
    }

    if req.set_as_default {
        *default_provider = name.clone();
        *default_model = resolved_model.clone();
    }

    Ok(ProviderUpsertOutcome {
        created: target_index.is_none(),
        name,
        renamed_from: rename_from,
        plaintext_key_cleared,
    })
}

// =============================================================================
// 编排：删除
// =============================================================================

/// 删除 provider，并清理其明文 key
///
/// 若删掉的是当前默认 provider，则把默认重置为列表里的第一个；
/// 列表空则清空默认值 —— 不能留一个指向已删除条目的 default_provider，
/// 否则下次启动会因找不到 provider 而失败。
pub fn remove_provider(
    general: &mut GeneralConfig,
    api_keys: &mut HashMap<String, ApiKeyValues>,
    name: &str,
) -> Result<Vec<String>, String> {
    let name = name.trim();
    let Some(idx) = general.providers.iter().position(|p| p.name == name) else {
        return Err(format!("提供商 '{}' 不存在", name));
    };
    general.providers.remove(idx);

    // 清除该 provider 的明文 key。
    //
    // 【为什么要按大小写不敏感遍历】api_keys 的键历史上存在多种写法：
    //   ① 小写（v1.0.375 起的规范形式）
    //   ② 原始大小写（v1.0.375 之前）
    //   ③ 重命名迁移过程中的其它形态
    // 逐一 try-remove 只能覆盖「恰好等于 name 或 name.to_lowercase()」的情况，
    // 漏掉的残键等于**删了 provider 却把密钥留在磁盘上** —— 安全上更糟。
    // 故用 retain 保留「与目标名不大小写等价」的键，等价于删掉全部变体。
    // 中文名不受 to_lowercase 影响，精确匹配即可，不会误删其它 provider。
    let target_lower = name.to_lowercase();
    api_keys.retain(|k, _| k.to_lowercase() != target_lower);

    if general.default_provider == name {
        general.default_provider = general
            .providers
            .first()
            .map(|p| p.name.clone())
            .unwrap_or_default();
    }

    // 清理降级链（fallback_models / auto_select_models / auto_fallback_model）
    // 里的悬空模型：被删提供商独供的模型留在链里只会在路由时被当「不可用」
    // 静默跳过——链条缩水且无任何提示。判定口径与路由一致：剩余任一提供商
    // 声明（available_models 含它、available_models 为空视为全认领、或它的
    // default_model 等于它）即保留；带 `{name}/` 前缀的显式条目同理。
    // 返回被剔除的条目，调用方据此提示用户。
    let claimed_by_remaining = |model: &str| {
        general.providers.iter().any(|p| {
            p.available_models.is_empty()
                || p.available_models.iter().any(|m| m == model)
                || (!p.model.is_empty() && p.model == model)
        })
    };
    let mut dropped: Vec<String> = Vec::new();
    general.fallback_models.retain(|m| {
        if claimed_by_remaining(m) {
            true
        } else {
            dropped.push(m.clone());
            false
        }
    });
    general.auto_select_models.retain(|m| {
        if claimed_by_remaining(m) {
            true
        } else {
            dropped.push(m.clone());
            false
        }
    });
    let fallback = general.auto_fallback_model.trim().to_string();
    if !fallback.is_empty() && !claimed_by_remaining(&fallback) {
        dropped.push(fallback.clone());
        general.auto_fallback_model.clear();
    }
    Ok(dropped)
}

// =============================================================================
//
// 编排：排序
// =============================================================================
///
/// 按给定顺序重排 providers，并把首个设为默认。
///
/// `fallback_models` 派生规则：默认 provider 之后的**所有** provider 的默认
/// 模型 —— 即「主模型失败时依次降级」的候选链。
pub fn reorder_providers(
    providers: &mut Vec<ProviderEntry>,
    default_provider: &mut String,
    fallback_models: &mut Vec<String>,
    ordered_names: &[String],
) -> Result<(), String> {
    // 校验：给出的名字必须与现有集合完全一致（不多不少）
    let existing: Vec<&str> = providers.iter().map(|p| p.name.as_str()).collect();
    if ordered_names.len() != existing.len() {
        return Err(format!(
            "顺序列表有 {} 项，但现有 provider 有 {} 项（需完整给出）",
            ordered_names.len(),
            existing.len()
        ));
    }
    for name in ordered_names {
        if !existing.contains(&name.as_str()) {
            return Err(format!("顺序列表中的 '{}' 不存在", name));
        }
    }

    let mut sorted: Vec<ProviderEntry> = Vec::with_capacity(providers.len());
    for name in ordered_names {
        if let Some(p) = providers.iter().find(|p| p.name == *name) {
            sorted.push(p.clone());
        }
    }
    *providers = sorted;

    if let Some(first) = providers.first() {
        *default_provider = first.name.clone();
        // fallback = 首项之后的全部默认模型（去重保序）
        let mut fb: Vec<String> = Vec::new();
        for p in providers.iter().skip(1) {
            if !fb.iter().any(|m| m == &p.model) {
                fb.push(p.model.clone());
            }
        }
        *fallback_models = fb;
    }
    Ok(())
}

/// 查找 api_key 对应的配置值（整个 key 池，考虑大小写兼容）
///
/// 需要「这个提供商到底配了哪几把」时用这个；只要一把的调用方用
/// [lookup_api_key]。
pub fn lookup_api_key_values<'a>(
    api_keys: &'a HashMap<String, ApiKeyValues>,
    provider_name: &str,
) -> Option<&'a ApiKeyValues> {
    api_keys
        .get(&provider_name.to_lowercase())
        .or_else(|| api_keys.get(provider_name))
}

/// 查找 api_key 对应的配置键名（考虑大小写兼容）
///
/// v1.0.375 起键名统一小写，但历史数据可能仍是原始大小写（甚至含中文，
/// 中文不受 to_lowercase 影响）。查找时两种都试，找不到返回 None。
///
/// 一个提供商配了多把 key 时返回**第一把**（优先级最高的那把）。
pub fn lookup_api_key<'a>(
    api_keys: &'a HashMap<String, ApiKeyValues>,
    provider_name: &str,
) -> Option<&'a str> {
    lookup_api_key_values(api_keys, provider_name).and_then(|values| values.first())
}

/// 查找某个提供商在 `[api_keys]` 里的**全部**明文 key（考虑大小写兼容）
///
/// 已清洗（去空白 / 去重），顺序即优先级。回显时记得脱敏 —— 这个函数给的是明文。
pub fn lookup_api_keys(
    api_keys: &HashMap<String, ApiKeyValues>,
    provider_name: &str,
) -> Vec<String> {
    lookup_api_key_values(api_keys, provider_name)
        .map(|values| values.keys())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn providers_fixture() -> Vec<ProviderEntry> {
        vec![
            ProviderEntry {
                name: "alpha".into(),
                provider_type: "custom".into(),
                api: None,
                model: "a-model".into(),
                available_models: vec!["a-model".into()],
                api_key_env: None,
                api_key_envs: Vec::new(),
                base_url: None,
                secret_key_env: None,
                send_stream_options: false,
                cache_ttl: None,
                cache_routing_key: None,
                extra_body: None,
                adapter_profile: None,
                compat: Default::default(),
            },
            ProviderEntry {
                name: "beta".into(),
                provider_type: "openai".into(),
                api: None,
                model: "b-model".into(),
                available_models: vec!["b-model".into()],
                api_key_env: None,
                api_key_envs: Vec::new(),
                base_url: None,
                secret_key_env: None,
                send_stream_options: false,
                cache_ttl: None,
                cache_routing_key: None,
                extra_body: None,
                adapter_profile: None,
                compat: Default::default(),
            },
        ]
    }

    fn req(name: &str) -> ProviderUpsertRequest {
        ProviderUpsertRequest {
            name: name.into(),
            provider_type: "openai".into(),
            model: "m1".into(),
            available_models: vec!["m1".into()],
            set_as_default: true,
            ..Default::default()
        }
    }

    // ── 名称校验 ──────────────────────────────────────────────────────────

    #[test]
    fn normalize_entry_model_heals_doubled_prefix() {
        let catalog = vec![
            "auto/hy4free".to_string(),
            "agnes/agnes-3.0-flash".to_string(),
        ];
        // 双前缀坏值 → 目录真名（本 bug 的实锤形态）
        assert_eq!(
            normalize_entry_model("magpie", "magpie/magpie/auto/hy4free", &catalog),
            "auto/hy4free"
        );
        // 单层限定值同样剥到目录真名
        assert_eq!(
            normalize_entry_model("magpie", "magpie/auto/hy4free", &catalog),
            "auto/hy4free"
        );
        // 已是目录真名 → 原样
        assert_eq!(
            normalize_entry_model("magpie", "auto/hy4free", &catalog),
            "auto/hy4free"
        );
        // 自样式前缀模型名整串在目录里 → 原样（v1.0.536 合法形态，不许误剥）
        let catalog2 = vec!["magpie/dots3/dots3-note-prev".to_string()];
        assert_eq!(
            normalize_entry_model("0.5折", "magpie/dots3/dots3-note-prev", &catalog2),
            "magpie/dots3/dots3-note-prev"
        );
        // 剥穿仍不在目录 → 原样（保持不可用语义）
        assert_eq!(
            normalize_entry_model("magpie", "magpie/totally-unknown", &catalog),
            "magpie/totally-unknown"
        );
        // 空目录 / 空模型 → 原样
        assert_eq!(normalize_entry_model("magpie", "magpie/x", &[]), "magpie/x");
        assert_eq!(normalize_entry_model("magpie", "", &catalog), "");
    }

    #[test]
    fn rejects_empty_name() {
        assert!(validate_provider_name("   ").is_err());
    }

    #[test]
    fn rejects_path_separators() {
        assert!(validate_provider_name("a/b").is_err());
        assert!(validate_provider_name("a\\b").is_err());
        assert!(validate_provider_name("../etc").is_err());
    }

    #[test]
    fn accepts_normal_name() {
        assert!(validate_provider_name("OpenRouter").is_ok());
        // 中文名合法（用户实测配置里就有 "小红书dots"）
        assert!(validate_provider_name("小红书dots").is_ok());
    }

    // ── 模型列表清洗 ──────────────────────────────────────────────────────

    #[test]
    fn sanitize_drops_blank_and_auto_marker_and_dedups() {
        let got = sanitize_model_list(&[
            "gpt-4".to_string(),
            "  ".to_string(),
            AUTO_MODEL_SELECT.to_string(),
            "gpt-4".to_string(),
            " claude ".to_string(),
        ]);
        assert_eq!(got, vec!["gpt-4".to_string(), "claude".to_string()]);
    }

    /// 回归（2026-11-30 会话）：magpie 目录同时登记 `workbuddy-ai/gpt-6.2-sol`
    /// 与 `magpie/workbuddy-ai/gpt-6.2-sol`，整串认领把带前缀值当真名发 API，
    /// 下一轮归一又变回裸名 → 一次真实「模型已切换」。
    #[test]
    fn sanitize_available_models_drops_redundant_own_prefix_duplicates() {
        let got = sanitize_available_models(
            "magpie",
            &[
                "workbuddy-ai/gpt-6.2-sol".to_string(),
                "magpie/workbuddy-ai/gpt-6.2-sol".to_string(),
                "loomy/deepseek-v4-flash-1017".to_string(),
                "magpie/loomy/deepseek-v4-flash-1017".to_string(),
            ],
        );
        assert_eq!(
            got,
            vec![
                "workbuddy-ai/gpt-6.2-sol".to_string(),
                "loomy/deepseek-v4-flash-1017".to_string(),
            ],
            "裸名存在时，带本提供商前缀的重复项应删除"
        );
    }

    /// 只有带前缀形态时不得删除：前缀可能是模型身份的一部分（0.5折 的
    /// `magpie/dots3/dots3-note-prev` 就靠整串认领送达网关）。
    #[test]
    fn sanitize_available_models_keeps_prefixed_only_entries() {
        let got = sanitize_available_models("0.5折", &["magpie/dots3/dots3-note-prev".to_string()]);
        assert_eq!(got, vec!["magpie/dots3/dots3-note-prev".to_string()]);

        let got =
            sanitize_available_models("magpie", &["magpie/workbuddy-ai/gpt-6.2-sol".to_string()]);
        assert_eq!(
            got,
            vec!["magpie/workbuddy-ai/gpt-6.2-sol".to_string()],
            "没有裸名基准时不得凭前缀猜测删除"
        );
    }

    #[test]
    fn default_model_falls_back_to_first_when_blank_or_marker() {
        let models = vec!["first".to_string(), "second".to_string()];
        assert_eq!(
            resolve_default_model("", &models).unwrap().0,
            "first",
            "空 model 应取第一个"
        );
        assert_eq!(
            resolve_default_model(AUTO_MODEL_SELECT, &models).unwrap().0,
            "first",
            "AUTO_MODEL_SELECT 哨兵不应成为默认模型"
        );
    }

    #[test]
    fn default_model_is_added_to_list_when_absent() {
        let models = vec!["a".to_string()];
        let (dm, ms) = resolve_default_model("z", &models).unwrap();
        assert_eq!(dm, "z");
        assert!(
            ms.contains(&"z".to_string()),
            "默认模型必须出现在可用列表里"
        );
    }

    #[test]
    fn rejects_empty_model_list() {
        assert!(resolve_default_model("m", &[]).is_err());
    }

    // ── upsert：新增 / 更新 / 重命名 ───────────────────────────────────────

    #[test]
    fn creates_new_provider() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::from("alpha");
        let mut dm = String::from("a-model");

        let out = upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, req("gamma")).unwrap();
        assert!(out.created);
        assert_eq!(ps.len(), 3);
        assert_eq!(dp, "gamma", "set_as_default 应生效");
        assert_eq!(dm, "m1");
    }

    #[test]
    fn same_name_updates_in_place() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::from("alpha");
        let mut dm = String::from("a-model");

        let mut r = req("alpha");
        r.model = "a2".into();
        let out = upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert!(!out.created, "同名应走更新分支而非新增");
        assert_eq!(ps.len(), 2, "同名更新不得改变条目数");
        assert_eq!(ps[0].model, "a2");
    }

    #[test]
    fn rename_migrates_api_key_and_default() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        keys.insert(
            "beta".to_string(),
            ApiKeyValues::Single("secret-key".to_string()),
        );
        let mut dp = String::from("beta");
        let mut dm = String::from("b-model");

        let mut r = req("beta-renamed");
        r.original_name = Some("beta".into());
        let out = upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert_eq!(out.renamed_from.as_deref(), Some("beta"));
        assert_eq!(
            keys.get("beta-renamed").and_then(|v| v.first()),
            Some("secret-key"),
            "重命名后明文 key 必须跟着迁移，否则等于丢 key"
        );
        assert!(!keys.contains_key("beta"));
        assert_eq!(dp, "beta-renamed", "默认 provider 应跟随重命名");
    }

    #[test]
    fn rename_migrates_legacy_uppercase_api_key() {
        // 真实历史场景：v1.0.375 之前 api_keys 的键用**原始大小写**存，
        // 而 provider 名本身也可能带大写（如 "Beta"）。此时重命名：
        //   第一步试小写键 "beta" → 未命中
        //   第二步试原名键 "Beta" → 命中，迁移成功
        // 若只查小写，迁移会静默丢 key，用户表现为「改完名字后要重新配密钥」。
        let mut ps = providers_fixture();
        ps[1].name = "Beta".to_string();
        let mut keys = HashMap::new();
        keys.insert(
            "Beta".to_string(),
            ApiKeyValues::Single("legacy-key".to_string()),
        );
        let mut dp = String::from("Beta");
        let mut dm = String::new();

        let mut r = req("beta2");
        r.original_name = Some("Beta".into());
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert_eq!(
            keys.get("beta2").and_then(|v| v.first()),
            Some("legacy-key"),
            "应能从历史原始大小写键迁移到统一小写的新键，否则等于丢 key"
        );
        assert!(!keys.contains_key("Beta"), "旧键应被移除，不留双份");
        assert_eq!(dp, "beta2", "默认 provider 应跟随重命名");
    }

    #[test]
    fn edit_missing_provider_errors() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("new-name");
        r.original_name = Some("ghost".into());
        assert!(upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).is_err());
    }

    #[test]
    fn setting_api_key_env_clears_plaintext_key() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        keys.insert(
            "alpha".to_string(),
            ApiKeyValues::Single("plain".to_string()),
        );
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_key_env = Some("ALPHA_KEY".into());
        let out = upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert!(out.plaintext_key_cleared);
        assert_eq!(ps[0].api_key_env.as_deref(), Some("ALPHA_KEY"));
        assert!(
            !keys.contains_key("alpha"),
            "走环境变量后应清掉明文，避免两份 key 不一致"
        );
    }

    #[test]
    fn api_key_env_none_keeps_existing_value() {
        // GUI 编辑时不改这一项 → None，必须保持原值
        let mut ps = providers_fixture();
        ps[0].api_key_env = Some("OLD_ENV".into());
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_key_env = None;
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();
        assert_eq!(ps[0].api_key_env.as_deref(), Some("OLD_ENV"));
    }

    #[test]
    fn api_key_env_empty_string_clears_field() {
        let mut ps = providers_fixture();
        ps[0].api_key_env = Some("OLD_ENV".into());
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_key_env = Some("".into());
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();
        assert!(ps[0].api_key_env.is_none(), "空串应显式清空该字段");
    }

    #[test]
    fn plaintext_api_key_written_lowercased() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("NewProv");
        r.api_key = Some("  sk-abc  ".into());
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        // 键名统一小写（v1.0.375 约定），值去掉首尾空白
        assert_eq!(keys.get("newprov").and_then(|v| v.first()), Some("sk-abc"));
    }

    // ── 多把 key（轮换池） ──────────────────────────────────────────────────

    #[test]
    fn plaintext_key_pool_is_written_in_priority_order() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("Pool");
        r.api_keys = Some(vec![
            "  sk-first ".to_string(),
            "".to_string(),
            "sk-second".to_string(),
            "sk-first".to_string(),
        ]);
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        let values = keys.get("pool").expect("应写入小写键");
        assert_eq!(
            values.keys(),
            vec!["sk-first".to_string(), "sk-second".to_string()],
            "顺序即优先级；空白与重复的要被洗掉"
        );
        assert!(
            matches!(values, ApiKeyValues::Many(_)),
            "两把以上才写成数组"
        );
    }

    #[test]
    fn single_key_in_pool_keeps_legacy_string_shape() {
        // 只给一把 → Single，落盘仍是字符串：旧版本二进制也能读这份配置
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_keys = Some(vec!["sk-alone".to_string()]);
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert_eq!(
            keys.get("alpha"),
            Some(&ApiKeyValues::Single("sk-alone".to_string()))
        );
    }

    #[test]
    fn empty_pool_request_keeps_existing_keys() {
        // GUI 回显的是掩码；用户没重新填 key 时保存，不能把真 key 清掉
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        keys.insert(
            "alpha".to_string(),
            ApiKeyValues::Many(vec!["sk-a".into(), "sk-b".into()]),
        );
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_keys = Some(vec![]);
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert_eq!(
            lookup_api_keys(&keys, "alpha"),
            vec!["sk-a".to_string(), "sk-b".to_string()],
            "空请求 = 不改动，而不是清空"
        );
    }

    #[test]
    fn env_pool_is_replaced_and_joined_with_primary_name() {
        let mut ps = providers_fixture();
        ps[0].api_key_env = Some("OLD_A".into());
        ps[0].api_key_envs = vec!["OLD_B".into()];
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_key_envs = Some(vec!["NEW_B".into(), "NEW_B".into(), " ".into()]);
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert_eq!(
            ps[0].api_key_env.as_deref(),
            Some("OLD_A"),
            "None = 不动主名"
        );
        assert_eq!(
            ps[0].env_var_names(),
            vec!["OLD_A".to_string(), "NEW_B".to_string()],
            "追加池整体替换，并与主名合成有序去重的池"
        );
    }

    #[test]
    fn env_pool_clears_plaintext_too() {
        // 与历史 api_key_env 行为一致：只要有任何一把来自 env，就不留明文
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        keys.insert(
            "alpha".to_string(),
            ApiKeyValues::Many(vec!["sk-a".into(), "sk-b".into()]),
        );
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.api_key_envs = Some(vec!["ALPHA_B".into()]);
        let out = upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert!(out.plaintext_key_cleared);
        assert!(!keys.contains_key("alpha"));
    }

    #[test]
    fn set_as_default_false_leaves_defaults_untouched() {
        let mut ps = providers_fixture();
        let mut keys = HashMap::new();
        let mut dp = String::from("alpha");
        let mut dm = String::from("a-model");

        let mut r = req("gamma");
        r.set_as_default = false;
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();

        assert_eq!(dp, "alpha", "未要求设默认时不应改动默认值");
        assert_eq!(dm, "a-model");
    }

    #[test]
    fn base_url_blank_becomes_none() {
        let mut ps = providers_fixture();
        ps[0].base_url = Some("https://old".into());
        let mut keys = HashMap::new();
        let mut dp = String::new();
        let mut dm = String::new();

        let mut r = req("alpha");
        r.base_url = "   ".into();
        upsert_provider(&mut ps, &mut keys, &mut dp, &mut dm, r).unwrap();
        assert!(ps[0].base_url.is_none());
    }

    // ── remove ────────────────────────────────────────────────────────────

    /// remove_provider 现在直接操作 `GeneralConfig`（含降级链清理）
    fn general_fixture() -> GeneralConfig {
        GeneralConfig {
            providers: providers_fixture(),
            default_provider: String::new(),
            ..Default::default()
        }
    }

    fn keys_unused() -> HashMap<String, ApiKeyValues> {
        HashMap::new()
    }

    #[test]
    fn remove_deletes_entry_and_its_key() {
        let mut general = general_fixture();
        let mut keys = HashMap::new();
        keys.insert("beta".to_string(), ApiKeyValues::Single("k".into()));
        general.default_provider = "beta".into();

        remove_provider(&mut general, &mut keys, "beta").unwrap();
        assert_eq!(general.providers.len(), 1);
        assert!(!keys.contains_key("beta"));
        assert_eq!(
            general.default_provider, "alpha",
            "删掉默认后应重置为列表首个"
        );
    }

    #[test]
    fn remove_missing_errors() {
        let mut general = general_fixture();
        let mut keys = HashMap::new();
        assert!(remove_provider(&mut general, &mut keys, "ghost").is_err());
    }

    #[test]
    fn remove_clears_legacy_case_variant_key() {
        // v1.0.442：provider 名是 "Beta" 但历史 key 以原始大小写存 "Beta"，
        // 而规范形式应为小写 "beta"。若只 try-remove 这两个精确值，
        // "BETA" 这类变体会残留 —— 删了 provider 却把密钥留在磁盘上。
        let mut general = general_fixture();
        general.providers[1].name = "Beta".into();
        let mut keys = HashMap::new();
        keys.insert(
            "BETA".to_string(),
            ApiKeyValues::Single("leftover-secret".into()),
        );

        remove_provider(&mut general, &mut keys, "Beta").unwrap();
        assert!(
            keys.is_empty(),
            "删除 provider 后不得残留任何大小写变体的明文密钥，实有: {:?}",
            keys.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn remove_keeps_other_providers_keys() {
        // 大小写不敏感清理不能误伤别的 provider
        let mut general = general_fixture();
        let mut keys = HashMap::new();
        keys.insert("alpha".to_string(), ApiKeyValues::Single("keep-me".into()));
        keys.insert(
            "gamma".to_string(),
            ApiKeyValues::Single("keep-me-too".into()),
        );

        remove_provider(&mut general, &mut keys, "beta").unwrap();
        assert_eq!(keys.len(), 2, "只该删被删 provider 的密钥");
        assert!(keys.contains_key("alpha"));
        assert!(keys.contains_key("gamma"));
    }

    #[test]
    fn remove_last_provider_clears_default() {
        let mut general = general_fixture();
        let mut keys = HashMap::new();
        general.default_provider = "alpha".into();

        remove_provider(&mut general, &mut keys, "alpha").unwrap();
        remove_provider(&mut general, &mut keys, "beta").unwrap();
        assert!(
            general.default_provider.is_empty(),
            "删光后不能留下悬空的默认 provider 名"
        );
    }

    #[test]
    fn remove_purges_dangling_models_from_fallback_chains() {
        // 删除提供商独供的模型后，降级链里的同名条目必须一并清掉——
        // 否则路由时被当「不可用」静默跳过，链条缩水且无提示
        let mut general = general_fixture();
        // beta 独供 b-model；alpha 也供 shared
        general.providers[1].available_models = vec!["b-model".into(), "shared".into()];
        general.providers[0].available_models = vec!["shared".into()];
        general.fallback_models = vec!["shared".into(), "b-model".into(), "beta/b-model".into()];
        general.auto_select_models = vec!["b-model".into()];
        general.auto_fallback_model = "b-model".into();

        let dropped = remove_provider(&mut general, &mut keys_unused(), "beta").unwrap();

        assert_eq!(
            general.fallback_models,
            vec!["shared".to_string()],
            "alpha 仍供 shared，保留"
        );
        assert!(
            general.auto_select_models.is_empty(),
            "b-model 只由 beta 供应，应清除"
        );
        assert!(general.auto_fallback_model.is_empty(), "兜底同理");
        assert!(dropped.contains(&"b-model".to_string()));
        assert!(dropped.contains(&"beta/b-model".to_string()));
        assert!(!dropped.contains(&"shared".to_string()));
    }

    // ── reorder ───────────────────────────────────────────────────────────

    #[test]
    fn reorder_sets_first_as_default_and_derives_fallback() {
        let mut ps = providers_fixture();
        let mut dp = String::from("alpha");
        let mut fb = Vec::new();

        reorder_providers(
            &mut ps,
            &mut dp,
            &mut fb,
            &["beta".to_string(), "alpha".to_string()],
        )
        .unwrap();
        assert_eq!(ps[0].name, "beta");
        assert_eq!(dp, "beta");
        assert_eq!(
            fb,
            vec!["a-model".to_string()],
            "fallback 应为其余 provider 的默认模型"
        );
    }

    #[test]
    fn reorder_rejects_incomplete_list() {
        let mut ps = providers_fixture();
        let mut dp = String::new();
        let mut fb = Vec::new();
        assert!(reorder_providers(&mut ps, &mut dp, &mut fb, &["beta".to_string()]).is_err());
    }

    #[test]
    fn reorder_rejects_unknown_name() {
        let mut ps = providers_fixture();
        let mut dp = String::new();
        let mut fb = Vec::new();
        assert!(reorder_providers(
            &mut ps,
            &mut dp,
            &mut fb,
            &["beta".to_string(), "ghost".to_string()]
        )
        .is_err());
    }

    // ── key 查找 ──────────────────────────────────────────────────────────

    #[test]
    fn lookup_api_key_tries_lowercase_then_exact() {
        let mut keys = HashMap::new();
        keys.insert(
            "openrouter".to_string(),
            ApiKeyValues::Single("lower".into()),
        );
        assert_eq!(lookup_api_key(&keys, "OpenRouter"), Some("lower"));

        let mut legacy = HashMap::new();
        legacy.insert(
            "MixedCase".to_string(),
            ApiKeyValues::Single("legacy".into()),
        );
        assert_eq!(lookup_api_key(&legacy, "MixedCase"), Some("legacy"));
    }
}
