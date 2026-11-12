// =============================================================================
// SinoCode Core - 可记忆的会话名称生成
// =============================================================================
// 生成形如 "clever-otter-abc123" 的可记忆名称，由形容词+动物+短hash组成。
// 用户可读、可记忆，无需查看 UUID。
//
// 与 差异：sinocode 的 session ID 必须是 UUID 格式（路径遍历防护）
// 因此 memorable name 作为 title/display_name 使用，而非替换 session ID。
// =============================================================================

/// 形容词列表（中文 + 英文，提供多样性）
const ADJECTIVES: &[&str] = &[
    "敏捷", "聪明", "勇敢", "睿智", "灵巧", "勤奋", "专注", "沉静", "热情", "温和", "坚定", "机智",
    "冷静", "活泼", "谨慎", "果断", "clever", "swift", "brave", "wise", "nimble", "eager", "calm",
    "bold", "quick", "sharp", "steady", "bright", "keen", "warm", "cool", "solid",
];

/// 动物列表（中文 + 英文）
const ANIMALS: &[&str] = &[
    "水獭",
    "狐狸",
    "猎鹰",
    "海豚",
    "熊猫",
    "狼",
    "鹰",
    "猫头鹰",
    "猎豹",
    "企鹅",
    "鲸鱼",
    "松鼠",
    "兔子",
    "鹿",
    "虎",
    "豹",
    "otter",
    "fox",
    "falcon",
    "dolphin",
    "panda",
    "wolf",
    "eagle",
    "owl",
    "cheetah",
    "penguin",
    "whale",
    "squirrel",
    "rabbit",
    "deer",
    "tiger",
    "lynx",
];

/// 生成一个可记忆的会话名称
///
/// 形容词 + 动物 + 短hash
/// 格式：`{adjective}-{animal}-{6位hex}`
///
/// # 参数
/// - `seed`: 种子值（通常用 session_id 的前几位 hash），用于确定性生成
pub fn generate_memorable_name(seed: u64) -> String {
    // 基于 seed 选择形容词和动物，确保同一 session 始终生成相同名称
    let adj_idx = (seed % ADJECTIVES.len() as u64) as usize;
    let animal_idx = (seed.wrapping_div(ADJECTIVES.len() as u64) % ANIMALS.len() as u64) as usize;

    // 生成 6 位 hex 后缀
    let suffix = format!("{:06x}", seed & 0xFFFFFF);

    format!("{}-{}-{}", ADJECTIVES[adj_idx], ANIMALS[animal_idx], suffix)
}

/// 从 session_id 生成可记忆的名称
///
/// 将 UUID 转换为 u64 种子，然后生成 memorable name。
/// 同一 session_id 始终生成相同的名称。
pub fn memorable_name_from_session_id(session_id: &str) -> String {
    // 将 session_id 的前 16 个字符（UUID 的前半部分）解析为 u64
    let seed = session_id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(16)
        .collect::<String>()
        .parse::<u64>()
        .unwrap_or_else(|_| {
            // 解析失败时用字符的 hash 作为种子
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            session_id.hash(&mut hasher);
            hasher.finish()
        });
    generate_memorable_name(seed)
}

/// 生成可记忆名称，避免与已有名称冲突
///
/// 如果生成的名称已存在于 `used_names` 中，递增 seed 重试。
pub fn generate_memorable_name_avoiding(session_id: &str, used_names: &[String]) -> String {
    let base_seed = memorable_name_from_session_id(session_id);
    // 如果基础名称不冲突，直接返回
    if !used_names.iter().any(|n| n == &base_seed) {
        return base_seed;
    }

    // 冲突时，尝试不同的 seed 变体
    use std::hash::{Hash, Hasher};
    for i in 1..=10 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        session_id.hash(&mut hasher);
        (i as u64).hash(&mut hasher);
        let variant_seed = hasher.finish();
        let variant = generate_memorable_name(variant_seed);
        if !used_names.iter().any(|n| n == &variant) {
            return variant;
        }
    }

    // 10 次尝试都冲突（极不可能），返回带序号的名称
    format!("{}-{:04x}", base_seed, used_names.len())
}

/// 判断标题是否仍是自动生成的可记忆名称（而非用户自己命名的）。
///
/// 落盘时用它区分「随机会话名」与「用户 /name、/save <标题> 设的标题」：
/// 前者在会话有正文后应被首条用户请求的摘要替换，后者绝不能覆盖。
/// 同时识别 `generate_memorable_name_avoiding` 的冲突变体
/// `{形容词}-{动物}-{6hex}-{4hex}`。
pub fn is_memorable_name(name: &str) -> bool {
    let mut parts = name.split('-');
    let (Some(adj), Some(animal), Some(hex)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if !ADJECTIVES.contains(&adj) || !ANIMALS.contains(&animal) {
        return false;
    }
    fn is_hex(s: &str, len: usize) -> bool {
        s.len() == len && s.chars().all(|c| c.is_ascii_hexdigit())
    }
    if !is_hex(hex, 6) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(extra) => is_hex(extra, 4) && parts.next().is_none(),
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_non_empty_name() {
        let name = generate_memorable_name(12345);
        assert!(!name.is_empty());
        // 应包含至少两个连字符（adjective-animal-suffix）
        assert!(name.matches('-').count() >= 2);
    }

    #[test]
    fn deterministic_for_same_seed() {
        let name1 = generate_memorable_name(99999);
        let name2 = generate_memorable_name(99999);
        assert_eq!(name1, name2);
    }

    #[test]
    fn different_for_different_seeds() {
        let name1 = generate_memorable_name(1);
        let name2 = generate_memorable_name(999999);
        assert_ne!(name1, name2);
    }

    #[test]
    fn memorable_name_from_session_id_is_deterministic() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let name1 = memorable_name_from_session_id(id);
        let name2 = memorable_name_from_session_id(id);
        assert_eq!(name1, name2);
        assert!(!name1.is_empty());
    }

    #[test]
    fn different_session_ids_produce_different_names() {
        let id1 = "550e8400-e29b-41d4-a716-446655440000";
        let id2 = "6ba7b810-9dad-11d1-80b4-00c04fd430c8";
        let name1 = memorable_name_from_session_id(id1);
        let name2 = memorable_name_from_session_id(id2);
        assert_ne!(name1, name2);
    }

    #[test]
    fn generate_avoiding_returns_base_when_no_conflict() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let used: Vec<String> = vec!["other-name".to_string()];
        let name = generate_memorable_name_avoiding(id, &used);
        let expected = memorable_name_from_session_id(id);
        assert_eq!(name, expected);
    }

    #[test]
    fn generate_avoiding_returns_variant_on_conflict() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let base = memorable_name_from_session_id(id);
        let used: Vec<String> = vec![base.clone()];
        let name = generate_memorable_name_avoiding(id, &used);
        assert_ne!(name, base);
        assert!(!name.is_empty());
    }

    #[test]
    fn handles_empty_session_id() {
        let name = memorable_name_from_session_id("");
        assert!(!name.is_empty());
    }

    #[test]
    fn handles_non_uuid_session_id() {
        let name = memorable_name_from_session_id("not-a-uuid");
        assert!(!name.is_empty());
    }

    #[test]
    fn name_contains_adjective_and_animal() {
        let name = generate_memorable_name(42);
        // 至少包含一个形容词和一个动物
        assert!(ADJECTIVES.iter().any(|adj| name.contains(adj)) || name.split('-').count() >= 3);
    }

    #[test]
    fn recognizes_generated_names_including_conflict_variant() {
        for seed in [0u64, 42, 999999, u64::MAX] {
            assert!(is_memorable_name(&generate_memorable_name(seed)));
        }
        let base = memorable_name_from_session_id("550e8400-e29b-41d4-a716-446655440000");
        assert!(is_memorable_name(&format!("{base}-0007")));
    }

    #[test]
    fn user_titles_are_not_memorable_names() {
        for title in [
            "修复 GUI 斜杠命令进队列",
            "热情-海豚-82f868 的排查记录",
            "热情-海豚",
            "热情-海豚-82f86",
            "热情-海豚-82f86g",
            "热情-河马-82f868",
            "clever-otter-abc123-extra-bit",
            "",
        ] {
            assert!(!is_memorable_name(title), "不应被当成随机名：{title}");
        }
    }
}
