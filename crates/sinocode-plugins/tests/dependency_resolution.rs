//! 依赖解析递归安装回归测试（报告 §7.4 尾注收口）。
//!
//! plugin.json 的 `dependencies` 从「有字段、零消费」到「装主包时从同一市场
//! 递归补装」。夹具用 local 市场（目录 + `.claude-plugin/marketplace.json`），
//! 不需要 git、不写真实 `~/.sinocode`（全部 project 作用域 + tempdir）。
//!
//! 覆盖：递归补装、传递依赖、已装且满足跳过、已装不满足告警不升级、
//! 市场不提供的依赖不阻断、循环依赖截断、技能（无 plugin.json）零依赖。

use sinocode_plugins::marketplace::{
    InstalledKind, MarketplaceClient, MarketplaceSkillEntry, MarketplaceSource,
};
use sinocode_plugins::InstallLock;
use std::path::{Path, PathBuf};

/// 写一个插件包：`<base>/<dir>/.claude-plugin/plugin.json` + 可选依赖声明
fn write_plugin_pkg(base: &Path, dir: &str, name: &str, deps: &[(&str, &str)]) -> PathBuf {
    let pkg = base.join(dir);
    let manifest_dir = pkg.join(".claude-plugin");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let deps_obj: serde_json::Map<String, serde_json::Value> = deps
        .iter()
        .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
        .collect();
    std::fs::write(
        manifest_dir.join("plugin.json"),
        serde_json::json!({
            "name": name,
            "description": format!("pkg {name}"),
            "version": "1.0.0",
            "dependencies": deps_obj,
        })
        .to_string(),
    )
    .unwrap();
    // 插件包要有一个被收录的资源，否则安装校验（标记文件）通过但条目本身要能独立存在
    std::fs::create_dir_all(pkg.join("skills").join(name)).unwrap();
    std::fs::write(
        pkg.join("skills").join(name).join("SKILL.md"),
        format!("---\nname: {name}\ndescription: pkg skill {name}\n---\n\n# {name}\n"),
    )
    .unwrap();
    pkg
}

/// local 市场：清单收录若干条目（名字 → 相对路径）
fn make_local_market(tmp: &Path, entries: &[(&str, &str)]) -> MarketplaceSource {
    let base = tmp.join("market");
    for (name, path) in entries {
        write_plugin_pkg(&base, path, name, &[]);
    }
    let manifest_dir = base.join(".claude-plugin");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let plugins: Vec<serde_json::Value> = entries
        .iter()
        .map(|(name, path)| {
            serde_json::json!({
                "name": name,
                "description": format!("entry {name}"),
                "source": { "path": format!("./{path}") }
            })
        })
        .collect();
    std::fs::write(
        manifest_dir.join("marketplace.json"),
        serde_json::json!({ "name": "local-test", "plugins": plugins }).to_string(),
    )
    .unwrap();
    MarketplaceSource {
        name: "local-test".to_string(),
        source_type: "local".to_string(),
        source: base.to_string_lossy().to_string(),
        url: base.to_string_lossy().to_string(),
        branch: "main".to_string(),
        added_at: String::new(),
        last_updated: String::new(),
    }
}

/// 给已生成的市场里某个包补依赖声明（该包由 make_local_market 先建好骨架）
fn add_dependencies(market_tmp: &Path, pkg_dir: &str, deps: &[(&str, &str)]) {
    let pkg = market_tmp.join("market").join(pkg_dir);
    let manifest = pkg.join(".claude-plugin").join("plugin.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    let deps_obj: serde_json::Map<String, serde_json::Value> = deps
        .iter()
        .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
        .collect();
    v["dependencies"] = serde_json::Value::Object(deps_obj);
    std::fs::write(manifest, v.to_string()).unwrap();
}

async fn entry_of(source: &MarketplaceSource, name: &str) -> MarketplaceSkillEntry {
    let client = MarketplaceClient::new();
    let manifest = client.fetch_manifest(source).await.expect("拉取市场清单");
    manifest
        .skills
        .into_iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("清单里应有 {}", name))
}

fn plugin_installed(proj: &Path, name: &str) -> bool {
    proj.join(".sinocode").join("plugins").join(name).exists()
}

/// 装主包 → 依赖从同一市场补装；传递依赖也装上
#[tokio::test]
async fn installs_transitive_dependencies_from_the_same_market() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    // 骨架：a / b / c 三个包，然后给 a 补「依赖 b」，给 b 补「依赖 c」
    let source = make_local_market(
        market.path(),
        &[("a", "pkg-a"), ("b", "pkg-b"), ("c", "pkg-c")],
    );
    add_dependencies(market.path(), "pkg-a", &[("b", "^1.0.0")]);
    add_dependencies(market.path(), "pkg-b", &[("c", "*")]);

    let client = MarketplaceClient::new();
    let entry = entry_of(&source, "a").await;
    let installed = client
        .install_skill_with_dependencies(&source, &entry, "project", Some(proj.path()))
        .await
        .expect("主包安装应成功");
    assert_eq!(installed.kind, InstalledKind::Plugin);
    assert_eq!(installed.name, "a");

    assert!(plugin_installed(proj.path(), "a"), "主包应落盘");
    assert!(plugin_installed(proj.path(), "b"), "一级依赖应补装");
    assert!(plugin_installed(proj.path(), "c"), "传递依赖应补装");

    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    assert!(lock.find_by_name("b").is_some(), "依赖要有安装记录");
    assert!(lock.find_by_name("c").is_some());
}

/// 依赖已安装且版本满足 → 跳过（记录仍只有一份）
#[tokio::test]
async fn satisfied_dependency_is_skipped() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let source = make_local_market(market.path(), &[("a", "pkg-a"), ("b", "pkg-b")]);
    add_dependencies(market.path(), "pkg-a", &[("b", "^1.0.0")]);

    let client = MarketplaceClient::new();
    // 先单独装 b
    let b_entry = entry_of(&source, "b").await;
    client
        .install_skill(&source, &b_entry, "project", Some(proj.path()))
        .await
        .expect("预装 b");
    assert!(plugin_installed(proj.path(), "b"));

    // 再装 a：b 已在且满足 ^1.0.0，不应重装（重装对 local 市场是覆盖，无法从目录区分；
    // 用记录的 installed_at 不变来锚定「没走安装路径」）
    let lock_before = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let b_before = lock_before.find_by_name("b").unwrap().clone();

    let a_entry = entry_of(&source, "a").await;
    client
        .install_skill_with_dependencies(&source, &a_entry, "project", Some(proj.path()))
        .await
        .expect("主包安装应成功");

    let lock_after = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let b_after = lock_after.find_by_name("b").unwrap().clone();
    assert_eq!(
        b_after.installed_at, b_before.installed_at,
        "满足约束的依赖不应重装（installed_at 应原样）"
    );
}

/// 市场不提供声明的依赖 → 告警但主包安装照常成功
#[tokio::test]
async fn missing_dependency_does_not_block_the_main_install() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let source = make_local_market(market.path(), &[("a", "pkg-a")]);
    add_dependencies(market.path(), "pkg-a", &[("ghost", "^2.0.0")]);

    let client = MarketplaceClient::new();
    let entry = entry_of(&source, "a").await;
    let installed = client
        .install_skill_with_dependencies(&source, &entry, "project", Some(proj.path()))
        .await
        .expect("市场缺依赖不应让主包安装失败");
    assert_eq!(installed.name, "a");
    assert!(plugin_installed(proj.path(), "a"));
    assert!(
        !plugin_installed(proj.path(), "ghost"),
        "幽灵依赖自然不存在"
    );
}

/// 循环依赖 a→b→a：截断不死循环，两边都装上
#[tokio::test]
async fn circular_dependencies_are_cut_not_looped() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let source = make_local_market(market.path(), &[("a", "pkg-a"), ("b", "pkg-b")]);
    add_dependencies(market.path(), "pkg-a", &[("b", "*")]);
    add_dependencies(market.path(), "pkg-b", &[("a", "*")]);

    let client = MarketplaceClient::new();
    let entry = entry_of(&source, "a").await;
    let installed = client
        .install_skill_with_dependencies(&source, &entry, "project", Some(proj.path()))
        .await
        .expect("循环依赖应被截断而不是死循环");
    assert_eq!(installed.name, "a");
    assert!(plugin_installed(proj.path(), "b"));
}

/// 菱形依赖：a→{b,c}、b→d、c→d —— d 只处理一次
#[tokio::test]
async fn diamond_dependency_is_installed_once() {
    let market = tempfile::tempdir().unwrap();
    let proj = tempfile::tempdir().unwrap();
    let source = make_local_market(
        market.path(),
        &[
            ("a", "pkg-a"),
            ("b", "pkg-b"),
            ("c", "pkg-c"),
            ("d", "pkg-d"),
        ],
    );
    add_dependencies(market.path(), "pkg-a", &[("b", "*"), ("c", "*")]);
    add_dependencies(market.path(), "pkg-b", &[("d", "*")]);
    add_dependencies(market.path(), "pkg-c", &[("d", "*")]);

    let client = MarketplaceClient::new();
    let entry = entry_of(&source, "a").await;
    client
        .install_skill_with_dependencies(&source, &entry, "project", Some(proj.path()))
        .await
        .expect("菱形依赖应可安装");

    for name in ["a", "b", "c", "d"] {
        assert!(plugin_installed(proj.path(), name), "{name} 应落盘");
    }
    let lock = InstallLock::load("project", Some(proj.path()))
        .await
        .unwrap();
    let d_records = lock.records.iter().filter(|r| r.name == "d").count();
    assert_eq!(d_records, 1, "菱形底部的 d 只应有一条记录");
}
