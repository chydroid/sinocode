// =============================================================================
// SinoCode Core - 上下文：项目指令文件加载
// =============================================================================

use super::*;

/// 指令文件的最大合并大小（字节）
pub(super) const MAX_INSTRUCTIONS_SIZE: usize = 64 * 1024; // 64 KiB

/// 读取指令文件：先读字节再按多编码解码（UTF-8 / GBK / Shift_JIS / Big5）。
///
/// 项目指令是用户手写的 Markdown，中文 Windows 编辑器常把它存成 GBK。
/// 直接 `read_to_string` 会整份失败并被调用点静默跳过，指令等于不存在。
fn read_instructions_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(sinocode_tools::decode_output(&bytes))
}

/// 在同一目录中查找指令文件，按优先级返回第一个找到的
///
/// 优先级：AGENTS.override.md > SINOCODE.override.md > AGENTS.md > SINOCODE.md > CLAUDE.md
pub(super) fn find_instruction_file(dir: &Path) -> Option<PathBuf> {
    let candidates = [
        "AGENTS.override.md",
        "SINOCODE.override.md",
        "AGENTS.md",
        "SINOCODE.md",
        "CLAUDE.md",
    ];
    for name in &candidates {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// 查找用户级全局指令文件
///
/// 发现顺序（优先级从高到低）：
/// 1. `~/.sinocode/SINOCODE.md`（sinocode 原生）
/// 2. `~/.config/sinocode/SINOCODE.md`（XDG 标准，多路径查找）
/// 3. `~/.claude/CLAUDE.md`（Claude Code 兼容）
pub(super) fn find_global_instructions() -> Option<PathBuf> {
    let file_names = ["SINOCODE.md", "AGENTS.md", "CLAUDE.md"];

    // 1. ~/.sinocode/（sinocode 原生主目录）
    if let Some(home) = dirs::home_dir() {
        let dir = home.join(".sinocode");
        for file_name in &file_names {
            let path = dir.join(file_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    // 2. ~/.config/sinocode/（XDG 标准路径，Linux 环境常用）
    if let Some(config_dir) = dirs::config_dir() {
        let dir = config_dir.join("sinocode");
        for file_name in &file_names {
            let path = dir.join(file_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    // 3. ~/.claude/（Claude Code 兼容）
    if let Some(home) = dirs::home_dir() {
        let dir = home.join(".claude");
        for file_name in &file_names {
            let path = dir.join(file_name);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    None
}

/// 处理 `@path/to/file.md` 导入语法
///
/// 将内容中的 `@path` 引用替换为对应文件的内容（递归，最大深度 3 层）。
pub(super) fn process_imports(content: &str, base_dir: &Path, depth: u32) -> String {
    if depth >= 3 {
        return content.to_string();
    }

    let mut result = String::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('@') && !trimmed.starts_with("@@") {
            let import_path = trimmed[1..].trim();
            // 跳过明显不是文件路径的（如 email 地址）
            if import_path.contains(' ') || import_path.contains('(') {
                result.push_str(line);
                result.push('\n');
                continue;
            }
            let resolved = if Path::new(import_path).is_absolute() {
                PathBuf::from(import_path)
            } else {
                base_dir.join(import_path)
            };
            // R15-DEEP-040: 添加文件大小限制和读取失败日志。
            // 1. 大小限制：防止恶意/误写的 SINOCODE.md 引用超大文件（如 /dev/zero）
            //    导致进程 OOM 崩溃。1MB 足以容纳任何合理的指令文件。
            // 2. 读取失败日志：原实现 if let Ok(...) 静默跳过读取失败，
            //    用户无法感知导入路径错误（如拼写错误、权限不足）。
            match std::fs::metadata(&resolved) {
                Ok(meta) => {
                    const MAX_IMPORT_SIZE: u64 = 1024 * 1024; // 1MB
                    if meta.len() > MAX_IMPORT_SIZE {
                        tracing::warn!(
                            "导入文件过大，已跳过: {} ({} bytes > {} bytes 上限)",
                            resolved.display(),
                            meta.len(),
                            MAX_IMPORT_SIZE
                        );
                        result.push_str(line);
                        result.push('\n');
                        continue;
                    }
                }
                Err(e) => {
                    tracing::debug!("导入路径不存在或无法访问: {} : {}", resolved.display(), e);
                    result.push_str(line);
                    result.push('\n');
                    continue;
                }
            }
            match read_instructions_text(&resolved) {
                Ok(imported) => {
                    let imported_dir = resolved.parent().unwrap_or(base_dir);
                    let processed = process_imports(&imported, imported_dir, depth + 1);
                    result.push_str(&processed);
                    result.push('\n');
                    continue;
                }
                Err(e) => {
                    tracing::warn!("导入文件读取失败: {} : {}", resolved.display(), e);
                    result.push_str(line);
                    result.push('\n');
                    continue;
                }
            }
        }
        result.push_str(line);
        result.push('\n');
    }
    // 移除末尾多余换行
    if result.ends_with('\n') && !content.ends_with('\n') {
        result.pop();
    }
    result
}

/// 读取项目指令文件（层级发现）
///
/// 对标 5 级 CLAUDE.md 层级和 AGENTS.md 层级发现。
///
/// # 发现顺序（从低到高优先级）
/// 1. **全局**：`~/.sinocode/SINOCODE.md`（用户级，所有项目通用）
/// 2. **项目根**：`SINOCODE.md` / `AGENTS.md` / `CLAUDE.md`（团队级，提交到版本控制）
/// 3. **子目录**：从项目根到当前工作目录，逐层收集指令文件
/// 4. **本地覆盖**：`SINOCODE.local.md` / `SINOCODE.override.md`（个人覆盖，gitignored）
///
/// 支持 `@path/to/file.md` 导入语法，递归展开引用文件内容。
/// 合并后总大小限制为 64 KiB。
pub fn load_project_instructions(project_root: &Path) -> Option<String> {
    load_project_instructions_with_cwd(project_root, project_root)
}

/// 一条已加载的指令来源。
///
/// 对标 DSH `agent-instructions` 的 `LoadedInstructionFile`：预算裁剪需要知道
/// 每个来源的**路径**，才能在模型可见的预算行里点名被省略/截断的文件。
/// `parts` 的顺序从最宽泛到最具体（全局 → 项目根 → 子目录 → 本地覆盖），
/// 与 DSH 的 `files` 顺序一致：裁剪时优先丢弃**最不具体**的来源。
struct InstructionPart {
    #[allow(dead_code)] // label 保留给诊断；预算行用的是 path
    label: String,
    path: PathBuf,
    content: String,
}

/// 把指令来源按稳定顺序拼成一段文本（与历史字节完全一致）。
fn join_instruction_parts(parts: &[InstructionPart]) -> String {
    let mut combined = String::new();
    for part in parts {
        if !combined.is_empty() {
            combined.push_str("\n\n---\n\n");
        }
        combined.push_str(&part.content);
    }
    combined
}

/// 相对项目根展示指令路径；不在项目根下（如全局指令）时展示原路径。
fn display_instruction_path(path: &Path, project_root: &Path) -> String {
    let rel = path.strip_prefix(project_root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// 生成模型可见的预算标记。仅在发生裁剪时出现，未裁剪时输出与历史字节一致。
///
/// 对标 DSH `Workspace instruction budget N bytes: omitted ...; truncated ...
/// from X to Y bytes`，让模型明确知道哪些指令没进入上下文，而不是静默丢失后
/// 仍自信地引用被裁掉的规则。
fn instruction_budget_marker(
    max_bytes: usize,
    omitted: &[InstructionPart],
    truncated: Option<(&InstructionPart, usize, usize)>,
    project_root: &Path,
) -> String {
    let mut details: Vec<String> = Vec::new();
    if !omitted.is_empty() {
        let names: Vec<String> = omitted
            .iter()
            .map(|p| display_instruction_path(&p.path, project_root))
            .collect();
        details.push(format!("omitted {}", names.join(", ")));
    }
    if let Some((part, original, included)) = truncated {
        details.push(format!(
            "truncated {} from {} to {} bytes",
            display_instruction_path(&part.path, project_root),
            original,
            included
        ));
    }
    format!(
        "<system-reminder>\nWorkspace instruction budget {} bytes: {}\n</system-reminder>",
        max_bytes,
        details.join("; ")
    )
}

/// 读取项目指令文件（带工作目录的层级发现）
///
/// `cwd` 用于确定子目录层级发现的终点。
///
/// 预算语义（对标 DSH `agent-instructions`）：
/// - 总大小不超限时原样返回，输出字节与历史完全一致（不破坏 prompt cache）；
/// - 超限时**从最宽泛的来源开始丢弃**，保留更具体的子目录/本地覆盖指令；
/// - 在模型可见的 `<system-reminder>` 预算行里点名被省略/截断的路径。
pub fn load_project_instructions_with_cwd(project_root: &Path, cwd: &Path) -> Option<String> {
    let mut parts: Vec<InstructionPart> = Vec::new();

    // 1. 全局指令（最宽泛）
    if let Some(global_path) = find_global_instructions() {
        if let Ok(content) = read_instructions_text(&global_path) {
            let processed =
                process_imports(&content, global_path.parent().unwrap_or(Path::new(".")), 0);
            parts.push(InstructionPart {
                label: "全局".to_string(),
                path: global_path.clone(),
                content: processed,
            });
            debug!("加载全局指令: {}", global_path.display());
        }
    }

    // 2. 项目根指令
    if let Some(root_path) = find_instruction_file(project_root) {
        if let Ok(content) = read_instructions_text(&root_path) {
            let processed = process_imports(&content, project_root, 0);
            parts.push(InstructionPart {
                label: "项目根".to_string(),
                path: root_path.clone(),
                content: processed,
            });
            debug!("加载项目根指令: {}", root_path.display());
        }
    }

    // 3. 子目录层级指令（从项目根的下一级到 cwd）
    if let Ok(relative) = cwd.strip_prefix(project_root) {
        let mut current = project_root.to_path_buf();
        for component in relative.components() {
            current = current.join(component);
            if let Some(dir_path) = find_instruction_file(&current) {
                if let Ok(content) = read_instructions_text(&dir_path) {
                    let processed = process_imports(&content, &current, 0);
                    parts.push(InstructionPart {
                        label: "子目录".to_string(),
                        path: dir_path.clone(),
                        content: processed,
                    });
                    debug!("加载子目录指令: {}", dir_path.display());
                }
            }
        }
    }

    // 4. 本地覆盖文件（最具体，SINOCODE.local.md）
    let local_candidates = ["SINOCODE.local.md", "AGENTS.local.md", "CLAUDE.local.md"];
    for name in &local_candidates {
        let local_path = cwd.join(name);
        if local_path.is_file() {
            if let Ok(content) = read_instructions_text(&local_path) {
                let processed = process_imports(&content, cwd, 0);
                parts.push(InstructionPart {
                    label: "本地覆盖".to_string(),
                    path: local_path.clone(),
                    content: processed,
                });
                debug!("加载本地覆盖指令: {}", local_path.display());
            }
            break;
        }
    }

    if parts.is_empty() {
        return None;
    }

    let full = join_instruction_parts(&parts);
    if full.len() <= MAX_INSTRUCTIONS_SIZE {
        info!(
            "加载项目指令: {} 个来源，总计 {} 字节",
            parts.len(),
            full.len()
        );
        return Some(full.trim().to_string());
    }

    warn!(
        "项目指令总大小 {} 字节超过限制 {} 字节，按优先级裁剪（保留更具体来源）",
        full.len(),
        MAX_INSTRUCTIONS_SIZE
    );

    // 先尝试从前面丢弃最宽泛的来源，直到剩余（含预算行）能放进预算。
    for start in 1..parts.len() {
        let marker =
            instruction_budget_marker(MAX_INSTRUCTIONS_SIZE, &parts[..start], None, project_root);
        let candidate = format!("{}\n\n{}", marker, join_instruction_parts(&parts[start..]));
        if candidate.len() <= MAX_INSTRUCTIONS_SIZE {
            info!(
                "项目指令裁剪: 省略 {} 个宽泛来源，保留 {} 个具体来源（{} 字节）",
                start,
                parts.len() - start,
                candidate.len()
            );
            return Some(candidate.trim().to_string());
        }
    }

    // 连最具体的单个来源都放不下：只保留它，截断内容到刚好装下预算行。
    let most_specific = parts.last().expect("parts 非空");
    let omitted = &parts[..parts.len() - 1];
    let original_len = most_specific.content.len();
    let content = &most_specific.content;
    let mut low = 0usize;
    let mut high = original_len;
    let mut best = String::new();
    while low <= high {
        let mid = low + (high - low) / 2;
        let mut end = mid.min(original_len);
        while end > 0 && !content.is_char_boundary(end) {
            end -= 1;
        }
        let marker = instruction_budget_marker(
            MAX_INSTRUCTIONS_SIZE,
            omitted,
            Some((most_specific, original_len, end)),
            project_root,
        );
        let candidate = format!("{}\n\n{}", marker, &content[..end]);
        if candidate.len() <= MAX_INSTRUCTIONS_SIZE {
            best = candidate;
            low = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            high = mid - 1;
        }
    }
    // 预算行本身极端情况下仍超限时，按字符边界兜底截断，绝不 panic。
    if best.len() > MAX_INSTRUCTIONS_SIZE {
        let mut end = MAX_INSTRUCTIONS_SIZE;
        while end > 0 && !best.is_char_boundary(end) {
            end -= 1;
        }
        best.truncate(end);
    }
    info!(
        "项目指令裁剪: 仅保留最具体来源并截断（{} → {} 字节）",
        original_len,
        best.len()
    );
    Some(best.trim().to_string())
}

/// 生成初始 SINOCODE.md 文件内容
///
/// 扫描项目结构，生成适合 AI Agent 理解的项目指令初稿。
pub fn generate_init_instructions(project_root: &Path) -> CoreResult<String> {
    let mut content = String::new();
    content.push_str("# SINOCODE.md\n\n");
    content.push_str("> 本文件为 AI 编码助手提供项目上下文，请按项目实际情况修改。\n\n");

    // 项目名称
    let project_name = project_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("项目");
    content.push_str(&format!("## 项目概述\n\n{}\n\n", project_name));

    // 技术栈检测
    content.push_str("## 技术栈\n\n");
    let mut stack_items = Vec::new();

    // Rust
    if project_root.join("Cargo.toml").exists() {
        stack_items.push("- **语言**: Rust");
        if project_root.join("Cargo.lock").exists() {
            stack_items.push("- **包管理**: Cargo (workspace)");
        }
    }
    // Node.js
    if project_root.join("package.json").exists() {
        stack_items.push("- **语言**: TypeScript / JavaScript");
        stack_items.push("- **包管理**: npm/yarn/pnpm");
    }
    // Python
    if project_root.join("pyproject.toml").exists()
        || project_root.join("requirements.txt").exists()
    {
        stack_items.push("- **语言**: Python");
        stack_items.push("- **包管理**: pip/poetry");
    }
    // Go
    if project_root.join("go.mod").exists() {
        stack_items.push("- **语言**: Go");
    }
    // Java
    if project_root.join("pom.xml").exists() || project_root.join("build.gradle").exists() {
        stack_items.push("- **语言**: Java/Kotlin");
        stack_items.push("- **构建工具**: Maven/Gradle");
    }

    if stack_items.is_empty() {
        stack_items.push("- **语言**: （请补充）");
    }
    for item in &stack_items {
        content.push_str(item);
        content.push('\n');
    }
    content.push('\n');

    // 项目结构
    content.push_str("## 项目结构\n\n```\n");
    if let Ok(entries) = std::fs::read_dir(project_root) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            if entry.path().is_dir() {
                dirs.push(name);
            } else {
                files.push(name);
            }
        }
        dirs.sort();
        files.sort();
        for d in &dirs {
            content.push_str(&format!("{}/\n", d));
        }
        for f in &files {
            content.push_str(&format!("{}\n", f));
        }
    }
    content.push_str("```\n\n");

    // 开发命令
    content.push_str("## 开发命令\n\n");
    if project_root.join("Cargo.toml").exists() {
        content.push_str("```bash\n");
        content.push_str("# 构建\n");
        content.push_str("cargo build\n\n");
        content.push_str("# 测试\n");
        content.push_str("cargo test --workspace\n\n");
        content.push_str("# 代码检查\n");
        content.push_str("cargo clippy --all-targets -- -D warnings\n");
        content.push_str("```\n\n");
    }
    if project_root.join("package.json").exists() {
        content.push_str("```bash\n");
        content.push_str("# 安装依赖\n");
        content.push_str("npm install\n\n");
        content.push_str("# 开发\n");
        content.push_str("npm run dev\n\n");
        content.push_str("# 测试\n");
        content.push_str("npm test\n");
        content.push_str("```\n\n");
    }

    // 编码规范
    content.push_str("## 编码规范\n\n");
    content.push_str("- 变量与函数命名有意义\n");
    content.push_str("- 注释解释「为什么」而非「是什么」\n");
    content.push_str("- 遵循现有代码风格\n");
    content.push_str("- 新功能配套测试\n\n");

    // 注意事项
    content.push_str("## 注意事项\n\n");
    content.push_str("<!-- 补充项目特定的注意事项，如：\n");
    content.push_str("- 不要修改 xxx 配置文件\n");
    content.push_str("- 数据库迁移需要先备份\n");
    content.push_str("- 环境变量在 .env 中配置\n");
    content.push_str("-->\n");

    Ok(content)
}
