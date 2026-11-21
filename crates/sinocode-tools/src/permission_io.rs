// =============================================================================
// SinoCode Tools - 权限规则加载（用户级 permissions.json + 项目级 settings.json）
// =============================================================================

//! 权限规则的**唯一**加载入口：CLI 与 GUI 共用同一份实现。
//!
//! 此前 GUI 的 `ToolContext.permission_rules` 恒为 `Default::default()`，
//! 用户在 CLI `/permissions` 里配的规则（以及项目级 `settings.json` 的
//! `permissions` 段）在 GUI 里从不生效——同一个工具在两个入口判定相反。
//! 规则表只有一份、加载只有一条路径，两侧才对得上。

use std::path::Path;

use crate::types::PermissionRules;

/// 读取用户级 `permissions.json`
///
/// 文件格式：`{"allow": [...], "deny": [...], "ask": [...]}`。
/// 文件不存在或内容不是合法 JSON 时返回空规则集（全部走默认行为）。
pub fn load_user_permission_rules(path: &Path) -> PermissionRules {
    // 读字节再解码，而不是 read_to_string：GBK 等非 UTF-8 文件解码会失败，
    // 旧实现直接返回空规则集，用户写下的 deny 一条都不生效（安全降级，
    // 2026-11-21 实测）。与 read_file 主路径共用同一套解码阶梯。
    let Ok(bytes) = std::fs::read(path) else {
        return PermissionRules::default();
    };
    let content = crate::decode_output(&bytes);
    let value: serde_json::Value =
        serde_json::from_str(&content).unwrap_or(serde_json::Value::Null);
    PermissionRules::from_json(&value)
}

/// 把项目级 `settings.json` 的 `permissions` 段并进规则集（追加去重）
///
/// 两个候选路径：`.claude/settings.json`（Claude Code 兼容）与
/// `.sinocode/settings.json`（SinoCode 格式），段格式同为
/// `{"permissions": {"allow": [...], "deny": [...], "ask": [...]}}`。
fn merge_settings_permissions(rules: &mut PermissionRules, project_dir: &Path) {
    let candidates = [
        project_dir.join(".claude").join("settings.json"),
        project_dir.join(".sinocode").join("settings.json"),
    ];
    for path in candidates {
        // 同 load_user_permission_rules：GBK 编码的 settings.json 不得被静默跳过，
        // 否则项目级 deny 规则整体失效。
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let content = crate::decode_output(&bytes);
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
            continue;
        };
        let Some(permissions) = value.get("permissions") else {
            continue;
        };
        let extra = PermissionRules::from_json(permissions);
        for rule in extra.allow {
            if !rules.allow.contains(&rule) {
                rules.allow.push(rule);
            }
        }
        for rule in extra.deny {
            if !rules.deny.contains(&rule) {
                rules.deny.push(rule);
            }
        }
        for rule in extra.ask {
            if !rules.ask.contains(&rule) {
                rules.ask.push(rule);
            }
        }
    }
}

/// 加载权限规则：用户级 `permissions.json` + 项目级 `settings.json`
///
/// 优先级：用户级（`/permissions` 命令管理的那份）→ 项目级 `settings.json`
/// （追加，不覆盖用户级显式配置）。
pub fn load_permission_rules(
    user_path: Option<&Path>,
    project_dir: Option<&Path>,
) -> PermissionRules {
    let mut rules = user_path
        .map(load_user_permission_rules)
        .unwrap_or_default();
    if let Some(dir) = project_dir {
        merge_settings_permissions(&mut rules, dir);
    }
    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn user_rules_are_loaded_from_permissions_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("permissions.json");
        write(
            &path,
            r#"{"allow": ["read_file"], "deny": ["write_file"], "ask": ["run_command"]}"#,
        );

        let rules = load_user_permission_rules(&path);

        assert_eq!(rules.allow, vec!["read_file".to_string()]);
        assert_eq!(rules.deny, vec!["write_file".to_string()]);
        assert_eq!(rules.ask, vec!["run_command".to_string()]);
    }

    #[test]
    fn missing_or_broken_file_yields_empty_rules() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.json");
        assert!(load_user_permission_rules(&missing).allow.is_empty());

        let broken = dir.path().join("broken.json");
        write(&broken, "{ not json");
        assert!(load_user_permission_rules(&broken).allow.is_empty());
    }

    #[test]
    fn project_settings_permissions_are_merged_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let user_path = dir.path().join("permissions.json");
        write(&user_path, r#"{"allow": ["read_file"]}"#);

        let project = dir.path().join("proj");
        write(
            &project.join(".sinocode").join("settings.json"),
            r#"{"permissions": {"allow": ["read_file", "glob"], "ask": ["run_command"]}}"#,
        );

        let rules = load_permission_rules(Some(&user_path), Some(&project));

        assert_eq!(
            rules.allow,
            vec!["read_file".to_string(), "glob".to_string()],
            "项目级规则应追加且不重复"
        );
        assert_eq!(rules.ask, vec!["run_command".to_string()]);
    }

    #[test]
    fn claude_compatible_settings_are_merged_too() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        write(
            &project.join(".claude").join("settings.json"),
            r#"{"permissions": {"deny": ["bash"]}}"#,
        );

        let rules = load_permission_rules(None, Some(&project));

        assert_eq!(rules.deny, vec!["bash".to_string()]);
    }

    /// 权限配置是非 UTF-8 编码（GBK）时，`deny` 规则不能静默丢失。
    ///
    /// 2026-11-21 排查：`load_user_permission_rules` / `merge_settings_permissions`
    /// 都用 `read_to_string`，GBK 文件解码失败后 `let Ok(..) else { return default }`
    /// 静默吞掉——用户写下的 `deny` 一条都不生效，属**安全降级**。
    /// JSON 规范虽要求 UTF-8，但中文 Windows 编辑器默认存 GBK，实机上很容易发生。
    #[cfg(windows)]
    #[test]
    fn gbk_encoded_permissions_are_not_silently_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("permissions.json");
        // 规则值用中文工具名不现实，这里只让**中文注释性字符串**触发非 UTF-8：
        // 内容为 {"deny":["write_file"],"note":"危险操作"} 的 GBK 字节。
        let gbk = encoding_rs::GBK
            .encode(r#"{"deny":["write_file"],"note":"危险操作"}"#)
            .0
            .into_owned();
        std::fs::write(&path, &gbk).unwrap();

        let rules = load_user_permission_rules(&path);

        assert_eq!(
            rules.deny,
            vec!["write_file".to_string()],
            "GBK 编码的 deny 规则不得被静默丢弃"
        );
    }
}
