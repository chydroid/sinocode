// =============================================================================
// Tauri Commands - 市场系统
// =============================================================================

use std::sync::Arc;

use crate::commands::plugins::reload_plugin_runtime;
use crate::commands::util::get_project_root;
use crate::AppState;

/// 列出已配置的市场源
#[tauri::command]
pub(crate) async fn marketplace_list() -> Result<Vec<sinocode_plugins::MarketplaceSource>, String> {
    let config = sinocode_plugins::MarketplaceConfig::load().await;
    Ok(config.marketplaces)
}

/// 添加市场源
#[tauri::command]
pub(crate) async fn marketplace_add(name: String, source: String) -> Result<(), String> {
    let parsed = sinocode_plugins::MarketplaceClient::parse_source(&name, &source)
        .map_err(|e| format!("解析市场源失败: {}", e))?;
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;
    config.add(parsed);
    config
        .save()
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;
    tracing::info!("市场源已添加: {}", name);
    Ok(())
}

/// 移除市场源
#[tauri::command]
pub(crate) async fn marketplace_remove(name: String) -> Result<(), String> {
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;
    if !config.remove(&name) {
        return Err(format!("未找到市场源: {}", name));
    }
    config
        .save()
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;
    tracing::info!("市场源已移除: {}", name);
    Ok(())
}

/// 更新市场清单缓存
#[tauri::command]
pub(crate) async fn marketplace_update(name: Option<String>) -> Result<(), String> {
    let client = sinocode_plugins::MarketplaceClient::new();
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;
    let sources_to_update: Vec<_> = match &name {
        Some(n) => config.find(n).into_iter().cloned().collect(),
        None => config.marketplaces.clone(),
    };

    for source in &sources_to_update {
        match client.fetch_manifest(source).await {
            Ok(manifest) => {
                config.touch(&source.name);
                tracing::info!(
                    "市场 {} 更新成功: {} 个技能",
                    source.name,
                    manifest.skills.len()
                );
            }
            Err(e) => {
                tracing::warn!("市场 {} 更新失败: {}", source.name, e);
            }
        }
    }
    config
        .save()
        .await
        .map_err(|e| format!("保存配置失败: {}", e))?;
    Ok(())
}

/// 搜索市场中的技能
///
/// R16-DEEP-031: 当所有市场源都拉取失败时返回 Err，让前端能区分"无结果"和"加载失败"。
#[tauri::command]
pub(crate) async fn marketplace_search(
    query: String,
    market_name: Option<String>,
) -> Result<Vec<sinocode_plugins::MarketplaceSkillEntry>, String> {
    let client = Arc::new(sinocode_plugins::MarketplaceClient::new());
    let mut config = sinocode_plugins::MarketplaceConfig::load().await;

    let sources_to_search: Vec<_> = match &market_name {
        Some(n) => config.find(n).into_iter().cloned().collect(),
        None => config.marketplaces.clone(),
    };

    if sources_to_search.is_empty() {
        return Err("未配置任何市场源".to_string());
    }

    let query_lower = query.to_lowercase();
    let mut results = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut success_count = 0;

    // R17-DEEP-032: 并行拉取所有市场清单，并对整体操作加全局超时。
    // 此前串行拉取 + 每个源内部多个 fallback URL 顺序尝试，在多个源 × 多个
    // URL 时累计可达数分钟，导致市场浏览"一直转圈"。现在并行 + 全局超时，
    // 即使网络再差也会在数秒内收敛并给出明确结果。
    let fetch_futures: Vec<_> = sources_to_search
        .iter()
        .map(|source| {
            let source = source.clone();
            let client = client.clone();
            async move {
                let fetched = client.fetch_manifest(&source).await;
                (source, fetched)
            }
        })
        .collect();

    let search_timeout = std::time::Duration::from_secs(30);
    let outcomes = match tokio::time::timeout(
        search_timeout,
        futures::future::join_all(fetch_futures),
    )
    .await
    {
        Ok(outcomes) => outcomes,
        Err(_) => {
            return Err(format!(
                "市场搜索超时（{} 秒内未完成）。国内网络访问 GitHub 可能不稳定，\
                 建议：1) 重试；2) 配置代理；3) 添加 Gitee 镜像市场源",
                search_timeout.as_secs()
            ));
        }
    };

    for (source, fetched) in outcomes {
        match fetched {
            Ok(manifest) => {
                success_count += 1;
                // 缓存成功拉取的清单，供网络失败时离线回退
                config.set_manifest_cache(&source.name, manifest.clone());
                for skill in manifest.skills {
                    if skill.name.to_lowercase().contains(&query_lower)
                        || skill.description.to_lowercase().contains(&query_lower)
                        || skill
                            .tags
                            .iter()
                            .any(|t| t.to_lowercase().contains(&query_lower))
                    {
                        results.push(skill);
                    }
                }
            }
            Err(e) => {
                // R17-DEEP-032: 网络拉取失败时，回退展示上次成功缓存的清单，
                // 避免"无结果"或"一直转圈"，并提示数据可能非最新。
                match config.cached_manifest(&source.name) {
                    Some(cached) if !cached.skills.is_empty() => {
                        success_count += 1;
                        tracing::warn!(
                            "市场 {} 拉取失败（{}），回退到缓存清单（{} 个技能）",
                            source.name,
                            e,
                            cached.skills.len()
                        );
                        for skill in &cached.skills {
                            if skill.name.to_lowercase().contains(&query_lower)
                                || skill.description.to_lowercase().contains(&query_lower)
                                || skill
                                    .tags
                                    .iter()
                                    .any(|t| t.to_lowercase().contains(&query_lower))
                            {
                                results.push(skill.clone());
                            }
                        }
                    }
                    _ => {
                        tracing::warn!("从市场 {} 拉取清单失败: {}", source.name, e);
                        errors.push(format!("{}: {}", source.name, e));
                    }
                }
            }
        }
    }

    // 保存成功拉取的清单缓存（含网络成功部分）
    let _ = config.save().await;

    // R16-DEEP-031: 所有市场都失败时返回 Err，让前端给出"加载失败"而非"无结果"的提示
    if success_count == 0 && !errors.is_empty() {
        return Err(format!(
            "所有市场源拉取失败（共 {} 个）：\n{}",
            errors.len(),
            errors.join("\n")
        ));
    }

    Ok(results)
}

/// 从市场安装技能
#[tauri::command]
pub(crate) async fn install_skill_from_marketplace(
    state: tauri::State<'_, Arc<AppState>>,
    market_name: String,
    skill_name: String,
    scope: String,
) -> Result<(), String> {
    install_skill_from_marketplace_impl(&state, &market_name, &skill_name, &scope).await
}

/// 市场安装核心逻辑（Tauri 命令与 GUI 聊天 `/plugin install` 共用同一落盘 + 热加载路径）。
pub(crate) async fn install_skill_from_marketplace_impl(
    state: &Arc<AppState>,
    market_name: &str,
    skill_name: &str,
    scope: &str,
) -> Result<(), String> {
    // 校验 scope：禁止路径遍历、绝对路径、空字节
    if scope.contains('\0') {
        return Err("scope 包含非法空字节".to_string());
    }
    let scope_path = std::path::Path::new(scope);
    if scope_path.is_absolute() {
        return Err(format!("scope 不允许使用绝对路径: {}", scope));
    }
    if scope_path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(format!("scope 不允许路径遍历 (..): {}", scope));
    }
    #[cfg(target_os = "windows")]
    {
        let bytes = scope.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' {
            return Err(format!("scope 不允许 Windows 盘符绝对路径: {}", scope));
        }
        if scope.contains("..\\") || scope.contains("\\..") {
            return Err(format!("scope 不允许路径遍历 (..): {}", scope));
        }
    }

    let project_root = get_project_root(state).await;
    let project_path = std::path::Path::new(&project_root);
    let client = sinocode_plugins::MarketplaceClient::new();
    let config = sinocode_plugins::MarketplaceConfig::load().await;

    // 市场名为空时（"全部市场"），在所有市场中搜索匹配条目
    let (source, entry) = if market_name.is_empty() {
        let mut found: Option<(
            sinocode_plugins::MarketplaceSource,
            sinocode_plugins::MarketplaceSkillEntry,
        )> = None;
        for src in &config.marketplaces {
            if let Ok(manifest) = client.fetch_manifest(src).await {
                if let Some(e) = manifest.skills.iter().find(|s| s.name == skill_name) {
                    found = Some((src.clone(), e.clone()));
                    break;
                }
            }
        }
        found.ok_or_else(|| format!("未在任何市场找到技能: {}", skill_name))?
    } else {
        let source = config
            .find(market_name)
            .cloned()
            .ok_or_else(|| format!("未找到市场源: {}", market_name))?;
        let manifest = client
            .fetch_manifest(&source)
            .await
            .map_err(|e| format!("拉取市场清单失败: {}", e))?;
        let entry = manifest
            .skills
            .iter()
            .find(|s| s.name == skill_name)
            .ok_or_else(|| format!("市场中未找到技能: {}", skill_name))?
            .clone();
        (source, entry)
    };

    // 带依赖解析：plugin.json 声明的子依赖从同一市场递归补装（缺失/失败告警不阻断）
    let installed = client
        .install_skill_with_dependencies(&source, &entry, scope, Some(project_path))
        .await
        .map_err(|e| format!("{}", e))?;
    let reload_root = get_project_root(state).await;
    reload_plugin_runtime(state, &reload_root).await?;
    tracing::info!(
        "{} {} 从市场 {} 安装完成",
        match installed.kind {
            sinocode_plugins::InstalledKind::Plugin => "插件包",
            _ => "技能",
        },
        installed.name,
        source.name
    );
    Ok(())
}

/// 从 Git URL 安装技能（含 GitHub 页面 URL 子路径、集合仓库全量安装支持）
#[tauri::command]
pub(crate) async fn install_skill_from_git(
    state: tauri::State<'_, Arc<AppState>>,
    git_url: String,
    scope: String,
    all: Option<bool>,
) -> Result<String, String> {
    install_skill_from_git_impl(&state, &git_url, &scope, all.unwrap_or(false)).await
}

/// Git 安装核心逻辑（Tauri 命令与 GUI 聊天 `/plugin install <git-url>` 共用）。
pub(crate) async fn install_skill_from_git_impl(
    state: &Arc<AppState>,
    git_url: &str,
    scope: &str,
    all: bool,
) -> Result<String, String> {
    let project_root = get_project_root(state).await;
    let project_path = std::path::Path::new(&project_root);
    let client = sinocode_plugins::MarketplaceClient::new();
    if !sinocode_plugins::MarketplaceClient::check_git_available() {
        return Err("系统未安装 git".to_string());
    }
    let installed = if all {
        let entries = client
            .install_all_skills_from_git(git_url, scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?;
        if entries.is_empty() {
            return Err("Git 仓库中未找到可安装的技能".to_string());
        }
        let names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
        reload_plugin_runtime(state, &project_root).await?;
        tracing::info!(
            "Git 集合仓库安装完成: 共 {} 个技能 ({})",
            names.len(),
            names.join(", ")
        );
        format!("共安装 {} 个技能: {}", names.len(), names.join(", "))
    } else {
        let installed = client
            .install_from_git(git_url, scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?;
        reload_plugin_runtime(state, &project_root).await?;
        tracing::info!(
            "{} {} 从 Git 安装完成",
            match installed.kind {
                sinocode_plugins::InstalledKind::Plugin => "插件包",
                _ => "技能",
            },
            installed.name
        );
        installed.name
    };
    Ok(installed)
}
