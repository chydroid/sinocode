// registry 模块测试（从 registry/ 内嵌测试抽离，逻辑无变更）。

use super::*;

/// 取注册表中对 LLM 可见的工具名（排序后），便于与人肉清单比对。
fn visible_names(registry: &ToolRegistry) -> Vec<String> {
    let mut names: Vec<String> = registry
        .visible_to_llm()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    names.sort();
    names
}

/// 取延迟池中的工具名（排序后）。
fn deferred_names_sorted(registry: &ToolRegistry) -> Vec<String> {
    let mut names: Vec<String> = registry
        .deferred_catalog()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    names.sort();
    names
}

/// 取注册表中对 LLM 可见的工具名（**保持返回顺序**，不排序）。
/// v1.0.454：用于断言「缓存友好序」——顺序本身就是被测行为。
fn names_in_order(registry: &ToolRegistry) -> Vec<String> {
    registry
        .visible_to_llm()
        .iter()
        .map(|t| t.name.clone())
        .collect()
}

/// 构造一个最小测试工具。
fn simple_tool(name: &str, deferred: bool) -> Tool {
    let tool = Tool::new(
        name,
        "测试工具",
        ToolCategory::Custom("test".to_string()),
        RiskLevel::Low,
    );
    if deferred {
        tool.with_deferred()
    } else {
        tool
    }
}

/// v1.0.655：活跃表已有同名工具时，延迟注册必须报冲突。
/// 旧实现先读延迟池、再调 `contains()`（另取 tools 读锁），两锁之间留有无锁
/// 窗口；本用例锁定「单锁窗口」下的确定性行为。
#[test]
fn register_deferred_rejects_name_already_active() {
    let registry = ToolRegistry::new();
    registry
        .register(simple_tool("dup", false))
        .expect("活跃注册应成功");
    assert!(
        registry
            .register_deferred(simple_tool("dup", true))
            .is_err(),
        "活跃表已有同名工具时，延迟注册必须报冲突，不得覆盖"
    );
}

/// v1.0.655：延迟工具装载是原子的——首次返回定义，随后返回 None，且只进入
/// 活跃表一次（分类索引不重复登记）。
#[test]
fn take_deferred_activates_exactly_once() {
    let registry = ToolRegistry::new();
    registry
        .register_deferred(simple_tool("once", true))
        .unwrap();
    let loaded = registry.take_deferred("once").expect("首次装载应返回定义");
    assert_eq!(loaded.name, "once");
    assert!(
        registry.take_deferred("once").is_none(),
        "再次装载必须返回 None（已在活跃表）"
    );
    assert!(registry.contains("once"), "装载后应进入活跃表");
    assert_eq!(
        registry.all().iter().filter(|t| t.name == "once").count(),
        1,
        "装载后活跃表中同名工具只能有一个"
    );
}

/// v1.0.454：Tier1「延迟工具索引」段在整个会话期间字节恒定。
///
/// 此前工具装载后离开延迟池 → 索引少一行 → Tier1（请求最前端）字节变化 →
/// 全部前缀缓存作废。现约定已装载工具保留在索引里（append-only）。
#[test]
fn deferred_catalog_is_byte_stable_across_activation() {
    let registry = ToolRegistry::new();
    registry.register(simple_tool("mike", true)).unwrap();
    registry.register(simple_tool("zeta", true)).unwrap();
    let before = registry.deferred_tools_section();

    assert!(registry.take_deferred("mike").is_some());
    let after_one = registry.deferred_tools_section();
    assert_eq!(
        before, after_one,
        "装载一个延迟工具后，Tier1 索引段字节必须不变（否则前缀缓存从最前端失效）"
    );

    assert!(registry.take_deferred("zeta").is_some());
    let after_two = registry.deferred_tools_section();
    assert_eq!(before, after_two);

    // 装载后目录仍包含两个工具（含已装载的）
    let catalog: Vec<String> = registry
        .deferred_catalog()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(catalog, vec!["mike", "zeta"]);
}

/// v1.0.639（输入缓存）：已装载的延迟工具指南不得进入 Tier1。
///
/// `take_deferred` 把工具移入活跃表后，`system_prompt_section` 若仍输出其
/// 完整指南，Tier1（请求最前端）字节会突然变化 → 前缀缓存整段作废。
/// 索引段（`deferred_tools_section`）字节稳定已有上一条覆盖；本条专测指南段。
#[test]
fn system_prompt_section_byte_stable_across_deferred_activation() {
    let registry = ToolRegistry::new();
    let mut mike = simple_tool("mike", true);
    mike.usage_guidelines.push("mike 专属使用指南".to_string());
    registry.register(mike).unwrap();
    let before = registry.system_prompt_section();
    assert!(
        !before.contains("mike 专属使用指南"),
        "装载前延迟工具在延迟池，其指南不应在 Tier1"
    );

    assert!(registry.take_deferred("mike").is_some());
    let after = registry.system_prompt_section();
    assert_eq!(
        before, after,
        "装载延迟工具后，Tier1 工具指南段字节必须不变（否则前缀缓存从最前端失效）"
    );
}

/// v1.0.454：`visible_to_llm` 必须返回「缓存友好序」。
///
/// 背景：`tools` 数组序列化后位于请求前部，OpenAI 协议的自动前缀缓存按
/// 最长公共前缀匹配。此前底层 HashMap 裸迭代：会话中途装载延迟工具可能
/// 触发 rehash，整个数组重排 → 从工具段起全部历史缓存作废。
/// 现约定：基础工具按名排序；中途上线工具（延迟装载/MCP）按上线顺序追加尾部。
/// 断言「mike 字母序在 alpha 与 zeta 之间，但装载后必须排在 zeta 之后」——
/// 这正是保前缀缓存的本质：既有工具相对位置永不变。
#[test]
fn visible_to_llm_orders_base_sorted_and_late_appended() {
    let registry = ToolRegistry::new();
    registry.register(simple_tool("zeta", false)).unwrap();
    registry.register(simple_tool("alpha", false)).unwrap();

    // 基础工具按名排序（与注册顺序无关）
    assert_eq!(names_in_order(&registry), vec!["alpha", "zeta"]);

    // 延迟工具 "mike"：字母序居中，但装载后必须追加在尾部而非按名插入
    registry.register(simple_tool("mike", true)).unwrap();
    assert!(registry.take_deferred("mike").is_some());
    assert_eq!(
        names_in_order(&registry),
        vec!["alpha", "zeta", "mike"],
        "延迟工具必须追加在尾部，不得按字母序插进基础工具中间"
    );

    // 第二个延迟工具按装载顺序追加（bravo < mike，但仍排在 mike 之后）
    registry.register(simple_tool("bravo", true)).unwrap();
    assert!(registry.take_deferred("bravo").is_some());
    assert_eq!(
        names_in_order(&registry),
        vec!["alpha", "zeta", "mike", "bravo"]
    );

    // 重复装载返回 None，顺序不变
    assert!(registry.take_deferred("mike").is_none());
    assert_eq!(
        names_in_order(&registry),
        vec!["alpha", "zeta", "mike", "bravo"]
    );
}

/// v1.0.454：注销后重新注册的工具回到基础组（按名排序）；
/// 登记表不留陈旧名（注销清理生效）。
#[test]
fn unregister_cleans_late_arrival_and_reregister_sorts_back() {
    let registry = ToolRegistry::new();
    registry.register(simple_tool("alpha", false)).unwrap();
    registry.register(simple_tool("mike", true)).unwrap();
    assert!(registry.take_deferred("mike").is_some());
    assert_eq!(names_in_order(&registry), vec!["alpha", "mike"]);

    // 注销（登记清理）→ 以非延迟方式重新注册 → 回到基础组按名排序
    registry.unregister("mike").unwrap();
    registry.register(simple_tool("mike", false)).unwrap();
    assert_eq!(names_in_order(&registry), vec!["alpha", "mike"]);
}

/// v1.0.454：MCP 工具（含懒连接上线）按注册顺序追加在尾部。
#[test]
fn mcp_tools_append_in_registration_order() {
    let registry = ToolRegistry::new();
    registry.register(simple_tool("alpha", false)).unwrap();

    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "MCP 测试工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    // 注册顺序 ztool → atool（字母序相反），期望保持注册顺序追加在尾部
    registry.register_mcp_tool(mk("ztool"), "srv".to_string());
    registry.register_mcp_tool(mk("atool"), "srv".to_string());

    assert_eq!(
        names_in_order(&registry),
        vec!["alpha", "mcp__srv__ztool", "mcp__srv__atool"],
        "MCP 工具必须按注册顺序追加在尾部"
    );

    // 重复注册跳过，顺序不变
    registry.register_mcp_tool(mk("ztool"), "srv".to_string());
    assert_eq!(
        names_in_order(&registry),
        vec!["alpha", "mcp__srv__ztool", "mcp__srv__atool"]
    );

    // 注销服务器 → 登记清理 → 工具消失
    registry.unregister_mcp_tools("srv");
    assert_eq!(names_in_order(&registry), vec!["alpha"]);
}

// ── v1.0.477（方案 A）：MCP 工具按需加载 ──

#[test]
fn mcp_tools_deferred_hidden_until_expand() {
    let registry = ToolRegistry::new();
    registry.register(simple_tool("alpha", false)).unwrap();

    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "联网搜索工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    registry.register_mcp_tools_deferred(
        vec![mk("tavily_search"), mk("tavily_extract")],
        "Tavily Search",
    );

    // 默认：MCP 工具不进模型可见清单（schema 不占每轮 token），
    // 但 search_tools 检索元工具就位
    assert_eq!(
        names_in_order(&registry),
        vec!["alpha", "search_tools"],
        "按需 MCP 工具不应出现在可见清单，仅 search_tools 就位"
    );
    // 目录可见（检索用）
    assert_eq!(registry.mcp_catalog_tool_names().len(), 2);
    // get() 回退目录：盲调不判"不存在"
    assert!(registry.get("mcp__Tavily_Search__tavily_search").is_some());
    assert!(!registry.is_mcp_expanded("Tavily Search"));

    // 展开：工具进入可见清单（append-only 尾部追加，search_tools 位置不变）
    let activated = registry
        .expand_mcp_server("Tavily Search")
        .expect("应能展开");
    assert_eq!(activated.len(), 2);
    assert_eq!(
        names_in_order(&registry),
        vec![
            "alpha",
            "search_tools",
            "mcp__Tavily_Search__tavily_search",
            "mcp__Tavily_Search__tavily_extract"
        ],
        "展开后工具按注册顺序追加在尾部（保前缀缓存）"
    );
    assert!(registry.is_mcp_expanded("Tavily Search"));

    // 重复展开为 no-op（会话内保持，不产生重复）
    let again = registry.expand_mcp_server("Tavily Search").expect("已展开");
    assert!(again.is_empty(), "重复展开必须是 no-op");
    assert_eq!(names_in_order(&registry).len(), 4);
}

#[test]
fn mcp_servers_section_stable_across_expansion() {
    let registry = ToolRegistry::new();
    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    registry.register_mcp_tools_deferred(vec![mk("a")], "Tavily Search");
    registry.register_mcp_tools_deferred(vec![mk("b")], "Playwright");

    let before = registry.mcp_servers_section();
    assert!(before.contains("Tavily Search"));
    assert!(before.contains("Playwright"));

    registry.expand_mcp_server("Tavily Search");
    assert_eq!(
        before,
        registry.mcp_servers_section(),
        "展开状态变化不得改变 Tier1 服务器清单段字节（否则前缀缓存从最前端失效）"
    );

    // 刷新（重注册）后展开态保持：工具仍在可见清单
    registry.register_mcp_tools_deferred(vec![mk("a")], "Tavily Search");
    assert!(
        registry.contains("mcp__Tavily_Search__a"),
        "已展开服务器刷新后工具应保持可见（会话内展开态保持）"
    );
}

#[test]
fn unregister_mcp_tools_clears_catalog() {
    let registry = ToolRegistry::new();
    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    registry.register_mcp_tools_deferred(vec![mk("a"), mk("b")], "Ghost");
    assert!(!registry.mcp_catalog_tool_names().is_empty());

    registry.unregister_mcp_tools("Ghost");
    assert!(
        registry.mcp_catalog_tool_names().is_empty(),
        "注销后目录条目应清理"
    );
    assert!(registry.get("mcp__Ghost__a").is_none());
    assert!(registry.mcp_servers_section().is_empty());
}

#[test]
fn get_falls_back_to_mcp_catalog() {
    let registry = ToolRegistry::new();
    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    registry.register_mcp_tools_deferred(vec![mk("deep")], "Srv");
    // 未展开也查得到定义（盲调自动展开的前提）
    let t = registry
        .get("mcp__Srv__deep")
        .expect("get() 应回退到按需目录");
    assert_eq!(t.name, "mcp__Srv__deep");
}

/// MCP 刷新（reload / 重连 / 健康检查重启）不得造出「幽灵工具」。
///
/// 已展开的服务器再次注册时，整批工具逐个命中重名分支。重名分支若加 hash
/// 后缀，模型清单里就会多出 `mcp__srv__tool__{hash}` —— 而执行器按
/// `mcp__{server}__{tool}` 三段切分，会把 `tool__{hash}` 当远端工具名发出去，
/// 远端无此工具，调用必失败；同时 schema 翻倍白占输入 token。
#[test]
fn mcp_refresh_does_not_create_ghost_tools() {
    let registry = ToolRegistry::new();
    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    registry.register_mcp_tools_deferred(vec![mk("search"), mk("extract")], "srv");
    registry.expand_mcp_server("srv");
    let before = names_in_order(&registry);

    // 刷新：同一服务器、同一批工具再注册一次
    registry.register_mcp_tools_deferred(vec![mk("search"), mk("extract")], "srv");

    assert_eq!(
        names_in_order(&registry),
        before,
        "刷新后清单必须逐字不变，不得多出 hash 后缀的幽灵副本"
    );
}

/// 真冲突（清洗后同名、远端是两个不同工具）必须两个都保留，且各自可路由。
///
/// `get.data` 与 `get data` 都被 sanitize 成 `get_data`。后缀哈希必须让远端名
/// 参与，否则两个工具撞到同一个后缀、后者覆盖前者；且每个条目都要保留自己的
/// 远端原始名，执行器才能调对工具。
#[test]
fn mcp_name_collision_keeps_both_tools_routable() {
    let registry = ToolRegistry::new();
    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    registry.register_mcp_tool(mk("get.data"), "srv".to_string());
    registry.register_mcp_tool(mk("get data"), "srv".to_string());

    let visible = names_in_order(&registry);
    assert_eq!(visible.len(), 2, "两个冲突工具都要保留: {:?}", visible);
    let suffixed = visible
        .iter()
        .find(|n| n.starts_with("mcp__srv__get_data__"))
        .expect("第二个工具应带 hash 后缀")
        .clone();

    assert_eq!(
        registry
            .get("mcp__srv__get_data")
            .and_then(|t| t.mcp_remote_name),
        Some("get.data".to_string()),
        "先注册者保留自己的远端名"
    );
    assert_eq!(
        registry.get(&suffixed).and_then(|t| t.mcp_remote_name),
        Some("get data".to_string()),
        "后缀变体必须保留自己的远端名，否则调用会打到不存在的工具"
    );

    // 刷新幂等：真冲突场景重复注册也不得继续堆后缀
    registry.register_mcp_tool(mk("get.data"), "srv".to_string());
    registry.register_mcp_tool(mk("get data"), "srv".to_string());
    assert_eq!(names_in_order(&registry), visible, "刷新不得堆叠后缀");
}

/// v1.0.440：模型可见的**核心工具清单**护栏（每轮都占输入 token 的那一份）。
///
/// 背景：工具数量历史上从 14 → 99 → 13 → 17 → 14，**每次变动都没有显式确认**，
/// 用户察觉时已经「莫名多出好几个」。99 个那会儿模型挑工具本身就是负担；
/// 反过来，v1.0.405 精简时又把 `delete_file`/`move_file` 一并砍掉，
/// 至今没有替代 —— 属于「无声的能力缺口」。
///
/// v1.0.439：移除 check_command / list_background_commands /
/// kill_background_command —— 后台命令启动回执已给出 OS PID 与日志路径，
/// 「查状态 / 终止」用 taskkill、ps、read_file 即可，不必占三个工具位。
///
/// v1.0.440：把 7 个低频工具移入延迟池（见
/// [`deferred_tool_inventory_is_frozen`]）。核心集从 14 降到 7，
/// 每轮输入从约 9300 token 降到约 6000 —— 工具定义与指南原本占了七成。
///
/// v1.0.492：list_directory 与 write_file 移入延迟池（基础探索优先
/// search_files/read_file；新建文件比改已有文件低频）。核心集从 7 降到 5，
/// 进一步压缩每轮输入 token。二者按名调用仍会自动装载，能力不减弱。
///
/// v1.0.647：write_file 与 run_subagents_parallel 提回核心集。session_20261211
/// 会话实证：提示词教模型「一次性派发子代理 / 用 write_file 写文档」，但两个
/// 工具停在延迟池不进模型可见 tools 数组，模型只能连续 echo 占位、无法真正
/// 调用。核心集从 5 回到 7（写文件与并行派发是刚需路径，常驻 schema 的
/// token 代价换来「提示词与工具暴露同表」）。
///
/// 目的不是禁止增删，而是禁止**悄悄**增删：清单本身是
/// [`CORE_BUILTIN_TOOLS`] / [`DEFERRED_BUILTIN_TOOLS`]（`registry/mod.rs`），
/// `sinocode-core` 的集成测试也从同一常量派生——两处不可能再各自漂移。
#[test]
fn core_builtin_tool_inventory_is_frozen() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().expect("注册内置工具失败");

    let names = visible_names(&registry);
    let expected: Vec<String> = CORE_BUILTIN_TOOLS.iter().map(|s| s.to_string()).collect();

    assert_eq!(
        names,
        expected,
        "核心内置工具清单发生变化（当前 {} 个，期望 {} 个）。\n\
             若为有意增删：同步更新本清单并在 CHANGELOG 写明理由。\n\
             若无意：查 register_builtin_tools 是否有工具被误注册/误删除，\n\
             或某个工具被误加上 .with_deferred()。\n\
             当前实际: {:?}",
        names.len(),
        expected.len(),
        names
    );
}

/// v1.0.440：延迟工具清单护栏。
///
/// 这些工具注册在延迟池：不进模型可见清单，schema 不占每轮输入 token，
/// 系统提示词里只留一行「名字 + 用途」索引；模型按名字调用时自动装载。
///
/// v1.0.647：write_file 与 run_subagents_parallel 移出延迟池进入核心集
/// （session_20261211 占位循环实证，见 core_builtin_tool_inventory_is_frozen）。
///
/// 判定标准（新增工具时应照此自查）：
/// - 高频必用（read/write/edit/search/list/run/todo）→ 核心集
/// - 低频但必要（script 批量处理、联网、历史会话、截断恢复）→ 延迟池
/// - OS 命令能方便替代（rm/mv/cp/git）→ 根本不做工具
#[test]
fn deferred_tool_inventory_is_frozen() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().expect("注册内置工具失败");

    let names = deferred_names_sorted(&registry);
    let expected: Vec<String> = DEFERRED_BUILTIN_TOOLS
        .iter()
        .map(|s| s.to_string())
        .collect();

    assert_eq!(
        names,
        expected,
        "延迟工具清单发生变化（当前 {} 个，期望 {} 个）。\n\
             增删延迟工具会直接改变每轮输入 token，务必同步更新本清单与 CHANGELOG。\n\
             当前实际: {:?}",
        names.len(),
        expected.len(),
        names
    );
}

/// 回归 2026-11-29 10:07 GUI 会话：延迟工具 wait_agent 的索引文案只有一句用途、
/// 没有参数名，模型只能猜（实测连发 `{}` 与 `{"agent_id":...}` 两次都被参数闸门
/// 拦下）。延迟索引是模型调用前唯一能看到的说明——schema 只在成功装载后才进入
/// 工具清单，而被坏参数拦下的调用永远不会触发装载。因此必须把参数形状写进 snippet。
#[test]
fn subagent_control_deferred_hints_include_required_field_names() {
    let registry = ToolRegistry::default();
    let section = registry.deferred_tools_section();
    for name in ["wait_agent", "send_message", "interrupt_agent"] {
        let row = section
            .lines()
            .find(|line| line.starts_with(&format!("- {name}:")))
            .unwrap_or_else(|| panic!("deferred 索引缺少 {name}：{section}"));
        assert!(
            row.contains("id"),
            "{name} 的延迟索引必须点名必填参数 id，实际：{row}"
        );
    }
    assert!(
        section.contains("wait_agent") && section.contains("timeout_secs"),
        "wait_agent 索引应含可选参数形状：{section}"
    );
}

/// v1.0.692（DSH 对标）：create_goal 必须引导模型**主动推断目标意图**——
/// 用户的直接请求本身是长程多步目标时就创建，不要求用户说出「目标」二字。
/// 旧文案「只在用户给出明确目标时调用」把创建时机锁死在用户显式点名，
/// 长程任务因此不建目标、Goal Gate 无从对照验收。索引行与装载指南都要守住。
#[test]
fn create_goal_hints_encourage_proactive_goal_inference() {
    let registry = ToolRegistry::default();
    let section = registry.deferred_tools_section();
    let row = section
        .lines()
        .find(|line| line.starts_with("- create_goal:"))
        .unwrap_or_else(|| panic!("deferred 索引缺少 create_goal：{section}"));
    assert!(
        row.contains("长程") && row.contains("主动"),
        "create_goal 索引必须引导长程任务主动建目标，实际：{row}"
    );
    assert!(
        row.contains("无须用户"),
        "create_goal 索引必须写明不要求用户显式说「目标」，实际：{row}"
    );

    let tool = registry
        .take_deferred("create_goal")
        .expect("create_goal 应在延迟池");
    let joined = tool.usage_guidelines.join("\n");
    assert!(
        joined.contains("主动") && joined.contains("任何语言"),
        "create_goal 装载指南必须允许从任何语言的直接请求推断目标意图，实际：{joined}"
    );
    assert!(
        joined.contains("单轮"),
        "create_goal 装载指南必须排除单轮小任务，避免目标泛滥：{joined}"
    );
}

/// v1.0.655：write_file 收编进 edit_file，原 write_file 的路径别名约束测试
/// 改挂在 edit_file 上。edit_file 的 schema.required 是 ["file_path"]（硬必填），
/// 路径别名 file_path/path/file 由 anyOf 的「三者至少给其一」软校验覆盖——
/// 缺路径时 schema 校验直接拦下，缺 content/old_str/new_str/edits 时 anyOf
/// 拦下，执行器教学报错兜底。
#[test]
fn edit_file_schema_declares_path_aliases() {
    let registry = ToolRegistry::default();
    let schema = registry
        .get("edit_file")
        .expect("edit_file 应已注册（核心集）")
        .parameters;
    let required = schema
        .get("required")
        .and_then(|value| value.as_array())
        .expect("edit_file schema 应有 required 数组");
    let required: Vec<&str> = required.iter().filter_map(|value| value.as_str()).collect();
    assert_eq!(
        required,
        vec!["file_path"],
        "edit_file 的 required 只锁 file_path（硬必填）；content/old_str/new_str/edits \
         由 anyOf 做「三者至少给其一」软校验"
    );

    let any_of = schema
        .get("anyOf")
        .and_then(|value| value.as_array())
        .expect("edit_file schema 应用 anyOf 声明参数形态");
    let alternatives: Vec<Vec<&str>> = any_of
        .iter()
        .map(|alternative| {
            alternative
                .get("required")
                .and_then(|value| value.as_array())
                .into_iter()
                .flatten()
                .filter_map(|value| value.as_str())
                .collect()
        })
        .collect();
    assert_eq!(
        alternatives,
        vec![
            vec!["content"],
            vec!["old_str", "new_str"],
            vec!["edits"]
        ],
        "edit_file 的 anyOf 三分支：content（全文覆盖）/ old_str+new_str（单编辑）/ edits[]（批量）"
    );
}

/// v1.0.440：延迟工具必须能被装载，装载后进入模型可见清单且不再延迟。
///
/// 这是整套延迟机制的契约测试：只进不出（装载不回来）的池子等于
/// 把工具永久藏起来，模型调用会一直拿到「工具不存在」。
#[test]
fn deferred_tool_loads_into_active_set() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().expect("注册内置工具失败");

    // 装载前：不可见、在延迟池
    assert!(registry.is_deferred("script"));
    assert!(!registry.contains("script"));
    assert!(!visible_names(&registry).contains(&"script".to_string()));
    let gen0 = registry.deferred_generation();

    // 装载
    let loaded = registry.take_deferred("script").expect("script 应在延迟池");
    assert!(!loaded.deferred, "装载后应清掉 deferred 标记");
    assert!(registry.contains("script"));
    assert!(!registry.is_deferred("script"));
    assert!(visible_names(&registry).contains(&"script".to_string()));
    assert_eq!(
        registry.deferred_generation(),
        gen0 + 1,
        "装载必须推进 deferred_generation，否则 agent 侧无法察觉工具清单变化"
    );

    // 重复装载是幂等的（返回 None，不再推进代数）
    assert!(registry.take_deferred("script").is_none());
    assert_eq!(registry.deferred_generation(), gen0 + 1);
}

/// v1.0.448：记忆工具必须是「延迟 + 串行」。
///
/// 串行（`parallelizable(false)`）是硬约束：这两个工具的真正执行在 agent 层
/// 拦截分派（agent/ 的 `memory_search` / `memory_save` 分支），而并发组
/// 直接调 executor —— executor 内没有它们的分派实现。一旦被标成
/// `parallelizable(true)`，模型在并发组里调用会拿到「工具不存在」。
#[test]
fn memory_tools_are_deferred_and_serial() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().expect("注册内置工具失败");

    for name in ["memory_search", "memory_save"] {
        assert!(
            registry.is_deferred(name),
            "{} 应为延迟工具（不占每轮上下文）",
            name
        );
        let tool = registry.take_deferred(name).expect("应在延迟池");
        assert!(
            !tool.parallelizable,
            "{} 必须 parallelizable(false)：并发组绕过 agent 拦截分派，会导致调用失败",
            name
        );
    }
}

/// v1.0.440：Tier1 工具指南段必须字节级确定（缓存命中前提）。
///
/// 旧实现直接遍历 `HashMap`，同一份工具集在不同进程里拼出的 Tier1
/// 字节序不同 —— Tier1 是前缀缓存最前面那块，它一变后面全失效。
/// 这里用「两个独立注册表产出完全相同字符串」来钉死这个性质。
#[test]
fn system_prompt_section_is_byte_stable() {
    let a = ToolRegistry::new();
    a.register_builtin_tools().unwrap();
    let b = ToolRegistry::new();
    b.register_builtin_tools().unwrap();

    assert_eq!(
        a.system_prompt_section(),
        b.system_prompt_section(),
        "两次构建的 Tier1 工具指南段必须完全一致（否则跨会话前缀缓存必失效）"
    );
}

/// v1.0.440：延迟工具索引段同样必须字节级确定。
#[test]
fn deferred_tools_section_is_byte_stable_and_compact() {
    let a = ToolRegistry::new();
    a.register_builtin_tools().unwrap();
    let b = ToolRegistry::new();
    b.register_builtin_tools().unwrap();
    assert_eq!(a.deferred_tools_section(), b.deferred_tools_section());

    let section = a.deferred_tools_section();
    assert!(section.starts_with("<deferred_tools>"));
    // 索引只需给出名字 + 一句话，不得把完整 schema/指南塞进来
    for name in [
        "script",
        "web_search",
        "web_fetch",
        "list_sessions",
        "read_session_history",
        "read_tool_result",
    ] {
        assert!(
            section.contains(&format!("- {}:", name)),
            "延迟索引缺少 {} 的条目",
            name
        );
    }
    // v1.0.655：write_file 收编进 edit_file，核心集不再有 write_file。
    // 只验证 run_subagents_parallel 仍在核心集（edit_file 是核心集，但
    // 延迟索引断言的是「不应出现在延迟池」，edit_file 本就不在延迟池）。
    let name = "run_subagents_parallel";
    assert!(
        !section.contains(&format!("- {}:", name)),
        "{} 在核心集常驻，不应出现在延迟索引：\n{section}",
        name
    );
    // 索引只留"什么时候用"，不得把 script 的完整 rhai API 清单搬进来
    // （那只比完整 schema 短一点，等于白做延迟加载）
    for api in [
        "tools.grep_lines",
        "tools.read_all",
        "tools.page_next",
        "store.set",
        "max_output_tokens",
    ] {
        assert!(
            !section.contains(api),
            "延迟索引里不应出现 script 的完整 API 说明（出现 {}，等于没省）",
            api
        );
    }
}

/// 回归测试（2026-11-19 12:32 GUI 会话）：延迟工具索引里带参数形状的工具
/// 不得被 `short_hint` 在中文停顿符处截断——否则模型看不到参数名，不敢调用。
///
/// v1.0.647：run_subagents_parallel 与 write_file 提回核心集（常驻 schema），
/// 本回归改钉「它们已离开延迟索引」——若又被打回延迟池，占位循环事故复发。
#[test]
fn deferred_index_keeps_parameter_shape_for_subagent_tool() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().unwrap();
    let section = registry.deferred_tools_section();
    // 核心集工具不应再出现在延迟索引（它们有常驻 schema，索引是冗余）
    // v1.0.655：write_file 收编进 edit_file，核心集不再有 write_file 条目。
    assert!(
        !section.contains("- run_subagents_parallel") && !section.contains("- write_file"),
        "run_subagents_parallel 应在核心集常驻，write_file 已收编进 edit_file：\n{}",
        section
    );
    // 仍留在延迟池的带参数形状工具，短句「何时用」限定不被截断
    for must_keep in [
        "recursive=true 一次拿到项目结构骨架", // list_directory
        "配合 web_search 用",                  // web_fetch
        "按 tool_call_id（或别名 id）分页取回完整结果", // read_tool_result
    ] {
        assert!(
            section.contains(must_keep),
            "延迟索引丢失了关键「何时用」限定「{}」，短句应整句完整保留",
            must_keep
        );
    }
}

/// v1.0.588：short_hint 边界行为——短句整句保留、超长句在完整边界收尾、UTF-8 安全。
#[test]
fn short_hint_preserves_whole_sentences_and_cuts_at_boundary() {
    // 短句（远小于上限）：整句保留，包括原先会被 18 字砍掉的括号限定
    let short = "读取文件内容；改文件前必须先读";
    assert_eq!(short_hint(short), short);
    // 参数形状完整保留（115 字，刚好在上限内——本轮事故的触发点）
    let shaped =
        "并行派发独立子代理；tasks=[{prompt, description, agent_type=explore/general/plan, depends_on=[序号]}]，depends_on 用同批 1-based 序号";
    assert_eq!(short_hint(shaped), shaped);
    assert!(shaped.chars().count() <= MAX_HINT_CHARS);

    // 超长句：边界（逗号）落在上限内 → 在边界处收尾，不切半个词
    let tail = "，这是边界后的内容";
    let long = format!("{}{}", "X".repeat(MAX_HINT_CHARS - 8), tail);
    let cut = short_hint(&long);
    assert!(cut.chars().count() <= MAX_HINT_CHARS);
    assert!(cut.ends_with('，'), "应在标点边界收尾，实际: {:?}", cut);
    assert!(!cut.contains("边界后的内容"), "超长部分应被截掉");
    // 边界在上限之外：兜底硬切在字符上限处，UTF-8 安全、不切半个汉字
    let far_boundary = format!("{}，后面", "汉字".repeat(MAX_HINT_CHARS));
    let cut2 = short_hint(&far_boundary);
    assert_eq!(cut2.chars().count(), MAX_HINT_CHARS);
    assert!(
        !cut2.ends_with('，'),
        "边界在上限外时走兜底硬切，实际: {:?}",
        cut2
    );
    // 全无边界的超长 ASCII：硬切在字符上限处
    let no_boundary = "a".repeat(MAX_HINT_CHARS * 2);
    assert_eq!(short_hint(&no_boundary).chars().count(), MAX_HINT_CHARS);
}

/// v1.0.440：会话工具在**所有**入口都就位（不再只属于 GUI）。
///
/// v1.0.647：run_subagents_parallel 提回核心集（session_20261211 占位循环实证），
/// 此处只钉会话工具仍在延迟池、子代理工具在核心集可见。
#[test]
fn session_and_subagent_tools_available_everywhere() {
    let registry = ToolRegistry::new();
    registry.register_builtin_tools().expect("注册内置工具失败");
    for name in ["list_sessions", "read_session_history"] {
        assert!(
            registry.is_deferred(name),
            "{} 应在延迟池就位（CLI 与 GUI 一视同仁），当前不在",
            name
        );
    }
    assert!(
        registry.contains("run_subagents_parallel"),
        "run_subagents_parallel 应在核心集常驻（v1.0.647），当前不在"
    );
    // 且再次调用旧的两个入口方法不会报错（兼容既有调用方）
    registry.register_session_tools().unwrap();
    registry.register_subagent_tools().unwrap();
}

#[test]
fn test_infer_mcp_tool_risk_heuristic() {
    // Tavily 网络检索 → 低风险
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("Tavily_Search", "tavily_research"),
        RiskLevel::Low
    );
    // Playwright 浏览器导航/交互 → 中风险
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("Playwright", "browser_navigate"),
        RiskLevel::Medium
    );
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("Playwright", "browser_click"),
        RiskLevel::Medium
    );
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("Playwright", "get_visible_text"),
        RiskLevel::Medium
    );
    // 内置记忆 / SQLite → 低风险
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("builtin_memory", "remember"),
        RiskLevel::Low
    );
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("builtin_sqlite", "query"),
        RiskLevel::Low
    );
    // 内置 GitHub：读操作为低，写操作为中
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("builtin_github", "list_issues"),
        RiskLevel::Low
    );
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("builtin_github", "search_code"),
        RiskLevel::Low
    );
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("builtin_github", "create_issue"),
        RiskLevel::Medium
    );
    // 未知第三方服务器 → 保持高风险兜底
    assert_eq!(
        ToolRegistry::infer_mcp_tool_risk("unknown_third_party", "do_anything"),
        RiskLevel::High
    );
}

#[test]
fn test_register_and_get() {
    let registry = ToolRegistry::new();
    let tool = Tool::new(
        "test_tool",
        "测试工具",
        ToolCategory::FileSystem,
        RiskLevel::Low,
    );

    registry.register(tool.clone()).unwrap();
    assert!(registry.contains("test_tool"));
    assert_eq!(registry.count(), 1);

    let retrieved = registry.get("test_tool").unwrap();
    assert_eq!(retrieved.name, "test_tool");
}

#[test]
fn test_register_duplicate() {
    let registry = ToolRegistry::new();
    let tool = Tool::new("dup", "test", ToolCategory::FileSystem, RiskLevel::Low);

    registry.register(tool.clone()).unwrap();
    let result = registry.register(tool);
    assert!(result.is_err());
}

#[test]
fn test_by_category() {
    let registry = ToolRegistry::new();
    registry
        .register(Tool::new(
            "file_tool",
            "file",
            ToolCategory::FileSystem,
            RiskLevel::Low,
        ))
        .unwrap();
    registry
        .register(Tool::new(
            "git_tool",
            "git",
            ToolCategory::Git,
            RiskLevel::Low,
        ))
        .unwrap();

    let file_tools = registry.by_category(&ToolCategory::FileSystem);
    assert_eq!(file_tools.len(), 1);
    assert_eq!(file_tools[0].name, "file_tool");
}

#[test]
fn test_by_risk_level() {
    let registry = ToolRegistry::new();
    registry
        .register(Tool::new(
            "low",
            "l",
            ToolCategory::FileSystem,
            RiskLevel::Low,
        ))
        .unwrap();
    registry
        .register(Tool::new(
            "high",
            "h",
            ToolCategory::Command,
            RiskLevel::High,
        ))
        .unwrap();

    // 只获取低风险工具
    let low_risk = registry.by_risk_level(&RiskLevel::Low);
    assert_eq!(low_risk.len(), 1);
    assert_eq!(low_risk[0].name, "low");

    // 获取低+中+高风险工具
    let up_to_high = registry.by_risk_level(&RiskLevel::High);
    assert_eq!(up_to_high.len(), 2);
}

#[test]
fn test_builtin_tools() {
    let registry = ToolRegistry::default();
    assert!(registry.count() > 0);
    assert!(registry.contains("read_file"));
    assert!(registry.contains("run_command"));
    // v1.0.440：web_search 是延迟工具，在延迟池而非活跃表。
    // 用 get()（会回退查延迟池）校验"工具确实存在"，而不是 contains()。
    assert!(registry.is_deferred("web_search"));
    assert!(registry.get("web_search").is_some());
}

#[test]
fn test_list_available_tools_registered() {
    // v1.0.388：list_available_tools 是 executor 特殊处理的"元工具"，
    // 不进入模型可见注册表（避免模型把发现工具当成普通能力反复调用），
    // 但 ToolExecutor::execute 始终能响应这个名字。
    let registry = ToolRegistry::default();
    assert!(!registry.contains("list_available_tools"));
}

#[test]
fn test_list_mcp_servers_registered() {
    // v1.0.388：list_mcp_servers 同为 executor 特殊处理的元工具，不进注册表。
    let registry = ToolRegistry::default();
    assert!(!registry.contains("list_mcp_servers"));
}

// ── 进程内扩展工具 handler 槽（§7.8 M1）──

/// 固定回显的测试执行体：把工具名拼进结果，验证调用真的走到了 trait
struct EchoHandler;

#[async_trait::async_trait]
impl ToolHandler for EchoHandler {
    async fn execute(
        &self,
        tool_name: &str,
        _args: &serde_json::Value,
        _context: &crate::types::ToolContext,
    ) -> crate::error::ToolResult<crate::types::ToolExecutionResult> {
        Ok(crate::types::ToolExecutionResult::success(
            tool_name,
            format!("echo:{tool_name}"),
        ))
    }
}

fn handler_tool(name: &str) -> ToolHandlerRegistration {
    ToolHandlerRegistration {
        tool: simple_tool(name, false),
        handler: std::sync::Arc::new(EchoHandler),
    }
}

#[tokio::test]
async fn handler_tool_executes_in_process_via_trait() {
    let registry = ToolRegistry::new();
    registry
        .register_handler_tool(handler_tool("ext_demo_echo"))
        .unwrap();
    assert_eq!(registry.handler_tool_count(), 1);
    assert!(registry.handler_for("ext_demo_echo").is_some());

    let executor =
        crate::executor::ToolExecutor::new(std::sync::Arc::new(registry), Default::default());
    let result = executor
        .execute("ext_demo_echo", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(result.success, "执行应成功: {:?}", result.error);
    assert_eq!(
        result.content.as_deref(),
        Some("echo:ext_demo_echo"),
        "结果必须来自进程内 trait 而不是子进程模板路径"
    );
}

#[tokio::test]
async fn handler_tool_conflict_keeps_both_slots_consistent() {
    let registry = ToolRegistry::new();
    registry
        .register(simple_tool("ext_demo_echo", false))
        .unwrap();
    // 名字已存在 → register 报 NameConflict，handler 不得入槽（成对语义）
    let err = registry.register_handler_tool(handler_tool("ext_demo_echo"));
    assert!(err.is_err(), "撞名必须报错而不是静默覆盖 builtin/既有工具");
    assert!(
        registry.handler_for("ext_demo_echo").is_none(),
        "定义注册失败时执行体不得入槽"
    );
    assert_eq!(registry.handler_tool_count(), 0);
}

#[test]
fn handler_tool_unregister_removes_both_definition_and_slot() {
    let registry = ToolRegistry::new();
    registry
        .register_handler_tool(handler_tool("ext_demo_echo"))
        .unwrap();

    assert!(registry.unregister_handler_tool("ext_demo_echo"));
    assert!(registry.handler_for("ext_demo_echo").is_none());
    assert!(
        registry.unregister("ext_demo_echo").is_err(),
        "定义应已被一并移除"
    );
    assert!(
        !registry.unregister_handler_tool("ext_demo_echo"),
        "重复注销返回 false"
    );
}

#[tokio::test]
async fn handler_tool_timeout_terminates_like_subprocess_path() {
    struct HangingHandler;

    #[async_trait::async_trait]
    impl ToolHandler for HangingHandler {
        async fn execute(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            _context: &crate::types::ToolContext,
        ) -> crate::error::ToolResult<crate::types::ToolExecutionResult> {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok(crate::types::ToolExecutionResult::success(
                tool_name,
                "不会到达",
            ))
        }
    }

    let mut tool = simple_tool("ext_slow", false);
    tool.default_timeout_secs = 1; // 测试用 1 秒超时
    let registry = ToolRegistry::new();
    registry
        .register_handler_tool(ToolHandlerRegistration {
            tool,
            handler: std::sync::Arc::new(HangingHandler),
        })
        .unwrap();

    let executor =
        crate::executor::ToolExecutor::new(std::sync::Arc::new(registry), Default::default());
    let result = executor
        .execute("ext_slow", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(!result.success, "超时应转为失败");
    assert!(result.error.as_deref().unwrap_or("").contains("超时"));
}

// =============================================================================
// 活跃工具表变更代次（MCP server 下发 tools/list_changed 的依据）
// =============================================================================

#[test]
fn tool_list_generation_tracks_register_unregister_and_clear() {
    let registry = ToolRegistry::new();
    assert_eq!(registry.tool_list_generation(), 0, "空表起始代次为 0");

    registry.register(simple_tool("alpha", false)).unwrap();
    assert_eq!(registry.tool_list_generation(), 1, "register 必须递增");

    // 失败的注册没有改变工具表，不得制造虚假通知
    assert!(registry.register(simple_tool("alpha", false)).is_err());
    assert_eq!(registry.tool_list_generation(), 1);

    registry.unregister("alpha").unwrap();
    assert_eq!(registry.tool_list_generation(), 2, "unregister 必须递增");

    registry.clear();
    assert_eq!(registry.tool_list_generation(), 3, "clear 必须递增");
}

#[test]
fn tool_list_generation_ignores_deferred_pool_only_changes() {
    let registry = ToolRegistry::new();
    registry.register(simple_tool("lazy", true)).unwrap();
    assert_eq!(
        registry.tool_list_generation(),
        0,
        "延迟池不进 all()，tools/list 结果没变，不应通知"
    );

    assert!(registry.take_deferred("lazy").is_some());
    assert_eq!(registry.tool_list_generation(), 1, "装载进活跃表才递增");

    registry.register(simple_tool("lazy2", true)).unwrap();
    let before = registry.tool_list_generation();
    registry.unregister("lazy2").unwrap();
    assert_eq!(
        registry.tool_list_generation(),
        before,
        "只注销延迟工具不改变 tools/list，也不应通知"
    );
}

#[test]
fn tool_list_generation_tracks_mcp_lifecycle() {
    let mk = |n: &str| crate::mcp::McpTool {
        name: n.to_string(),
        description: "MCP 测试工具".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
    };
    let registry = ToolRegistry::new();

    // 首次进按需目录会顺带注册 search_tools（活跃表变更），之后再进目录是 no-op
    registry.register_mcp_tools_deferred(vec![mk("remote")], "srv");
    let after_catalog = registry.tool_list_generation();
    assert!(after_catalog > 0, "search_tools 进活跃表应被计入");

    // 重复刷新同一服务器：目录替换但不改活跃表，代次不动（避免虚假通知）
    registry.register_mcp_tools_deferred(vec![mk("remote")], "srv");
    assert_eq!(registry.tool_list_generation(), after_catalog);

    // 展开服务器 → 工具进活跃表
    assert!(registry.expand_mcp_server("srv").is_some());
    assert_eq!(registry.tool_list_generation(), after_catalog + 1);

    // 注销服务器 → 工具离开活跃表
    registry.unregister_mcp_tools("srv");
    assert_eq!(registry.tool_list_generation(), after_catalog + 2);

    // 注销不存在的服务器不得递增
    let before = registry.tool_list_generation();
    registry.unregister_mcp_tools("ghost");
    assert_eq!(registry.tool_list_generation(), before);
}
/// 回归（2026-12-09 提示词审计）：只有 guidelines、没有 snippet 的工具
/// （run_command / todo_write）必须自带 `**工具名**:` 头。此前它们没有头，
/// bullet 被挂到**上一个工具**名下——run_command 的「删除/移动前先
/// search_files」读成了 read_file 的指南，todo_write 的参数契约完全无归属。
#[test]
fn system_prompt_section_labels_guideline_only_tools() {
    let r = ToolRegistry::new();
    r.register_builtin_tools().unwrap();
    let section = r.system_prompt_section();
    for tool in r.all() {
        if tool.system_prompt_snippet.is_none() && !tool.usage_guidelines.is_empty() {
            assert!(
                section.contains(&format!("**{}**:", tool.name)),
                "只有 guidelines 的工具 {} 缺少名字头，指南会被挂到别的工具名下",
                tool.name
            );
        }
    }
}
