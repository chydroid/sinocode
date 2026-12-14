// =============================================================================
// SinoCode Tools - 工具执行器：结果缓存与文件锁
// =============================================================================

use super::*;

impl ToolExecutor {
    /// 判断工具是否为写操作
    ///
    /// 写操作在执行前需要自动创建检查点。
    /// v1.0.405：随工具精简收窄——delete_file/move_file/copy_file/apply_patch/
    /// 编辑族旧名等在 execute() 入口已由 resolve_tool_name 改写为
    /// run_command/edit_file，且这些工具不再注册，枚举它们永不可达；
    /// 此处只保留 registry 门禁后实际可达的写工具。
    pub(super) fn is_write_operation(tool_name: &str) -> bool {
        // v1.0.655：write_file 收编进 edit_file，归一后只会看到 edit_file。
        matches!(tool_name, "edit_file" | "run_command")
    }

    /// 计算工具结果缓存键
    ///
    /// 对涉及文件路径的只读工具（read_file/file_info/list_directory 等），
    /// 将文件/目录的 mtime 纳入缓存键，确保文件在外部被修改后缓存自动失效（智能失效）。
    /// 无文件路径参数的工具（grep/glob）使用工具名+参数哈希。
    ///
    /// # v1.0.428：键必须区分**额度模式**
    ///
    /// 同一份「工具名 + 参数」在两种模式下的**输出并不相同**：
    /// 模型模式按小页额度截断，脚本模式按大页额度。共用一个键的后果是
    /// 先跑过模型侧后，脚本调用会**命中模型侧那份小结果** —— 双额度形同虚设，
    /// 且这类错误极隐蔽：功能都「正常」，只是脚本拿到的数据比预期少。
    ///
    /// 故把模式并入键。代价是最多多占一份缓存条目，可以接受。
    /// 计算缓存键
    ///
    /// 【v1.0.430 修】mtime 必须用**与工具执行相同的基准目录**解析
    ///
    /// 原实现用 `std::fs::metadata(path)`，它按**进程当前工作目录**解析；
    /// 而 `read_file` 内部用 `context.working_dir` 解析相对路径。
    /// 两者不同（进程 cwd 从不与 `working_dir` 同步）时：
    ///
    /// - 相对路径在进程 cwd 下不存在 → `metadata` 失败 → mtime **恒为 0**
    /// - 键里 mtime 恒为 0 → **文件改了也不会失效**
    ///
    /// 后果是生产级的：文件被外部修改后，缓存仍返回**陈旧内容**，
    /// 且因为「键一直相同」，命中率反而是 100% —— 越用越错。
    ///
    /// 修法：按工具的解析基准（`context.working_dir`）先解析成绝对路径再取 mtime。
    /// 解析失败时**不缓存**（返回 `None` 让调用方跳过缓存），
    /// 宁可少命中也不能返回陈旧数据。
    pub(super) fn compute_cache_key(
        tool_name: &str,
        args: &serde_json::Value,
        context: &ToolContext,
    ) -> Option<String> {
        let path_arg = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .or_else(|| args.get("dir"))
            .and_then(|v| v.as_str());

        // 额度模式后缀：空串（模型侧）与 "@s"（脚本侧）互不命中
        let mode = if script_result_mode() { "@s" } else { "" };
        let args_part = args_hash(args);

        let Some(path_arg) = path_arg else {
            return Some(format!("{}:{}{}", tool_name, args_part, mode));
        };

        // 【关键】与工具执行同基准：先按 context.working_dir 解析
        let resolved = resolve_path(path_arg, context).ok()?;
        let mtime = std::fs::metadata(&resolved)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());

        mtime.map(|m| format!("{}:{}{}:{}", tool_name, args_part, mode, m))
    }

    /// 判断工具是否为可缓存的只读幂等工具
    ///
    /// 工具结果缓存：仅对不产生副作用且结果确定的工具启用缓存。
    /// web_fetch/web_search 不缓存（外部状态随时变化），run_command 不缓存（副作用）。
    /// v1.0.405：名单收窄为注册表真实存在的规范名（grep/glob/list_files/file_info
    /// 等旧名经 resolve_tool_name 改写到 search_files/list_directory 后才到达成这里，
    /// 旧名条目永不命中属死条件）；search_files 只读幂等、缓存随写操作清除，可缓存；
    /// read_tool_result 只读本地保留存储，可缓存。
    pub(super) fn is_cacheable_read_only(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "read_file" | "list_directory" | "search_files" | "read_tool_result"
        )
    }

    /// R9-IMPROVE-002:
    /// 限制工具输出大小，保护会话历史、prompt cache 和远程协议。
    ///
    /// 当工具输出超过 `MAX_TOOL_OUTPUT_CHARS`（512KB 字符数）时，
    /// 截断并添加可见提示，引导 Agent 使用文件重定向处理大输出。
    const MAX_TOOL_OUTPUT_CHARS: usize = 512 * 1024; // 512KB

    pub(super) fn cap_tool_output(
        tool_name: &str,
        mut result: ToolExecutionResult,
    ) -> ToolExecutionResult {
        let content = match &result.content {
            Some(s) => s,
            None => return result,
        };
        let char_count = content.chars().count();
        if char_count <= Self::MAX_TOOL_OUTPUT_CHARS {
            return result;
        }

        // 截断到 MAX_TOOL_OUTPUT_CHARS 字符（保留前部）
        let truncated: String = content.chars().take(Self::MAX_TOOL_OUTPUT_CHARS).collect();
        result.content = Some(format!(
            "{}\n\n[工具输出已被截断: 工具 `{}` 产生了 {} 字符的输出，\
             仅保留前 {} 字符以保护会话历史和 prompt cache。\
             保留部分可用 read_tool_result 工具按 tool_call_id 分页读取；\
             需要超出保留部分的完整输出时，用 run_command 重定向大输出到文件（如 `命令 > out.log`）再用 read_file 读取。]",
            truncated,
            tool_name,
            char_count,
            Self::MAX_TOOL_OUTPUT_CHARS,
        ));
        result
    }

    /// 清空工具结果缓存
    ///
    /// 在写操作执行前调用，确保后续读取获取最新文件内容。
    pub fn clear_result_cache(&self) {
        if let Ok(mut cache) = self.result_cache.lock() {
            cache.clear();
        }
    }

    /// 当前缓存条目数（供测试与将来加命中率指标用）
    ///
    /// 【v1.0.430 新增】此前 `result_cache` **零测试覆盖** ——
    /// 没有任何接口能观测它，只能靠猜。缺陷②（缓存命中绕过输出封顶）
    /// 之所以能长期存在，根因就是「不可观测」。
    pub fn result_cache_len(&self) -> usize {
        self.result_cache.lock().map(|c| c.len()).unwrap_or(0)
    }

    /// 某组参数是否会命中缓存（**不改变缓存状态**）
    ///
    /// 与真实命中判定走**完全相同**的键计算，因此可用来在测试里
    /// 断言「该命中/该不命中」，而不必依赖对 executor 内部状态的猜测。
    pub fn result_cache_contains(&self, tool_name: &str, args: &serde_json::Value) -> bool {
        if !Self::is_cacheable_read_only(tool_name) {
            return false;
        }
        match Self::compute_cache_key(tool_name, args, &self.context) {
            Some(key) => self
                .result_cache
                .lock()
                .map(|c| c.contains_key(&key))
                .unwrap_or(false),
            None => false,
        }
    }

    /// 从工具参数中提取受影响的文件路径
    ///
    /// v1.0.405：随工具精简收窄——delete_file/move_file/copy_file/create_directory/
    /// apply_patch/hash_edit/multi_file_edit 及行级编辑族旧名的提取臂已删除：
    /// 这些工具不再注册，旧名在 execute() 入口经 resolve_tool_name 改写，
    /// 分支永不匹配。门禁后可达的写工具中仅 edit_file 能静态确定
    /// 受影响文件（v1.0.655 write_file 收编进 edit_file）；run_command
    /// 可能影响任意文件，无法从参数确定（返回空）。
    pub(super) fn extract_affected_files(tool_name: &str, args: &serde_json::Value) -> Vec<String> {
        match tool_name {
            "edit_file" => args
                .get("file_path")
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// v1.0.419：为本次调用的受影响文件按序取写锁，返回的守卫需持有到调用结束。
    ///
    /// 返回 `Vec` 而非单个守卫，是为将来某个工具一次影响多个文件时仍能保持
    /// **死锁安全**：多把锁按**规范化路径字典序**获取，任何两个并发调用不可能
    /// 以相反顺序持锁（经典 AB-BA 死锁）。当前可达的写工具只影响 1 个文件，
    /// 排序不产生额外开销。
    ///
    /// 非写工具或路径无法静态确定（如 `run_command`）时返回空 `Vec`，
    /// 调用方无锁可持，行为与本版之前完全一致。
    pub async fn lock_affected_files(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Vec<crate::file_mutation_queue::FileLockGuard> {
        let raw = Self::extract_affected_files(tool_name, args);
        if raw.is_empty() {
            return Vec::new();
        }
        // v1.0.505：去重挪到锁键之后，且键用 realpath 而非词法。
        //
        // 原实现按**原始字符串**排序去重，同一个文件的两种拼写（`a.txt` 与
        // `a/./a.txt`、大小写不同的 Windows 路径、symlink 两条路径）会各自取锁；
        // 而 tokio Mutex **不可重入**——同一任务对同一把锁取第二次会当场自死锁。
        // 当前可达的写工具每次只影响 1 个文件所以没暴露，但这是接多文件编辑前的
        // 必修项。基目录用 `context.working_dir`，与写工具 resolve_path 同一基准，
        // 否则相对拼写与绝对拼写会落到两把锁上，互斥直接失效。
        let working_dir = std::path::PathBuf::from(&self.context.working_dir);
        let mut keys: Vec<std::path::PathBuf> = raw
            .iter()
            .map(|p| {
                let path = std::path::Path::new(p);
                let absolute = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    working_dir.join(path)
                };
                crate::file_mutation_queue::lock_key(&absolute)
            })
            .collect();
        // 规范化后去重 + 字典序，保证无重复锁与一致获取顺序
        keys.sort();
        keys.dedup();
        let mut guards = Vec::with_capacity(keys.len());
        for key in keys {
            guards.push(self.file_queue.lock(&key).await);
        }
        guards
    }
}
