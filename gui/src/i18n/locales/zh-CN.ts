// 简体中文翻译
const zhCN = {
  // ChatPanel
  "chat.title": "AI 助手",
  "chat.placeholder": "向 AI 助手提问",
  "chat.send.hint": "Ctrl+Enter 发送消息",
  "chat.thinking": "思考中...",
  "chat.review.running": "正在自动审查：{dimension}（第 {index} 项），完成后自动结束…",
  "chat.new_session": "新对话",
  "chat.new_session_short": "新建会话",
  "chat.restored_session": "恢复会话",
  "chat.empty_session": "新会话",

  // 回放
  "chat.replay": "回放",
  "chat.replay.tooltip": "回放历史事件流",
  "chat.replay.progress": "回放中",
  "chat.replay.stop": "停止",
  "chat.replay.stop_tooltip": "停止回放",
  "chat.replay.no_events": "无可回放的事件",
  "chat.replay.agent_running": "Agent 运行中，无法开始回放",
  "chat.replay.in_progress": "回放进行中，请先停止回放",
  "chat.replay.speed": "回放速度",

  // 会话标签右键导出
  "chat.export.title": "导出：{title}",
  "chat.export.html": "导出为 HTML",
  "chat.export.markdown": "导出为 Markdown",
  "chat.export.done": "会话已导出",
  "chat.export.failed": "导出会话失败",
  "chat.export.empty": "该会话暂无消息可导出",

  // 对话历史（第二行下拉）
  "chat.history": "对话历史",
  "chat.history.empty": "暂无历史对话",
  "chat.history.messages": "条消息",
  "chat.history.load_failed": "加载对话历史失败",
  "chat.history.running_blocked": "当前对话正在运行，请先停止后再切换到其他会话",
  "chat.loading": "加载中...",
  "chat.nav.dots": "对话导航（点击跳转到对应轮次）",

  // Accept/Reject
  "chat.accept": "接受",
  "chat.reject": "拒绝并回滚",
  "chat.accepted": "已接受",
  "chat.rejected": "已回滚",
  "chat.accept.tooltip": "接受此次文件修改",
  "chat.reject.tooltip": "拒绝并回滚此次文件修改",

  // 重试
  "chat.retry": "重试",
  "chat.retry.tooltip": "重试上次消息",
  "chat.retry.no_message": "无法找到要重试的消息",
  "chat.retry.failed": "重试失败",

  // 工具调用
  "chat.tool.running": "运行中...",
  "chat.tool.subagent_progress": "并行子代理进度",
  "chat.tool.subagent_done": "已完成",
  // v1.0.436：批次结束后的执行明细标题（运行中显示「已完成」）
  "chat.tool.subagent_summary": "子代理执行明细",
  // v1.0.436：长耗时工具的实时秒数，如「运行中... 42s」
  "chat.tool.elapsed": "已用",
  "chat.tool.success": "完成",
  "chat.tool.error": "失败",
  "chat.tool.error_reason": "失败原因：",
  "chat.tool.retried": "已重试成功",
  "chat.tool.interrupted": "已中断",
  "chat.tool.input": "输入:",
  "chat.tool.streaming_args": "参数生成中",

  // ask_user 交互卡片
  "chat.ask_user.title": "需要你确认",
  "chat.ask_user.empty_question": "（问题为空）",
  "chat.ask_user.no_options": "（无可用选项）",
  "chat.ask_user.custom_placeholder": "请输入你的回答...",
  "chat.ask_user.submit": "发送",
  "chat.ask_user.answered": "已选择，等待继续",
  "chat.ask_user.send_failed": "发送回答失败",
  "chat.ask_user.confirm": "确认",
  "chat.ask_user.cancel": "取消",
  "chat.ask_user.editor_placeholder": "请输入或编辑你的回答...",
  // R-v1.0.309: select/confirm 两阶段交互新增词条
  "chat.ask_user.selected": "已选择：",
  "chat.ask_user.note_optional": "补充说明（可选）",
  "chat.ask_user.note_placeholder": "需要补充的内容...",
  "chat.ask_user.note_label": "补充",
  "chat.ask_user.back": "← 返回重选",
  "chat.ask_user.submit_without_note": "直接提交",
  "chat.compact.requested": "正在压缩上下文...",

  // R-v1.0.309: 飞书双向通知
  "settings.feishu.title": "飞书双向通知",
  "settings.feishu.enabled": "启用飞书通知",
  "settings.feishu.enabled_desc": "Agent 完成任务或 ask_user 等待超时 30 分钟时发送飞书消息",
  "settings.feishu.app_id": "App ID",
  "settings.feishu.app_secret": "App Secret",
  "settings.feishu.target": "接收方（open_id 或群 chat_id）",
  "settings.feishu.target_hint": "open_id 以 ou_ 开头（个人），chat_id 以 oc_ 开头（群）",
  "settings.feishu.timeout": "ask_user 超时分钟数",
  "settings.feishu.test_conn": "测试连接",
  "settings.feishu.test_send": "发送测试消息",
  "settings.feishu.testing": "测试中...",
  "settings.feishu.guide_title": "飞书开放平台配置步骤",
  "settings.feishu.guide_1": "1. 打开 open.feishu.cn/app → 顶部「企业自建应用」→ 点「创建企业自建应用」",
  "settings.feishu.guide_2": "2. 左侧「凭证与基础信息」→ 顶部「应用凭证」区块 → 复制 App ID / App Secret 填到下面",
  "settings.feishu.guide_3": "3. 左侧「添加应用能力」→「按能力添加」→「机器人」→ 点「添加」",
  "settings.feishu.guide_4": "4. 左侧「权限管理」→ 搜索框逐个搜索并勾选 → 点「开通权限」。必开：im:message（获取与发送单聊、群组消息）、im:message.p2p_msg:readonly（读取用户发给机器人的单聊消息）；群里 @机器人 再加 im:message.group_at_msg.include_bot:readonly；要发群再加 im:chat",
  "settings.feishu.guide_5": "5. 左侧「事件与回调」→「事件配置」→ 点「订阅方式」选「使用 长连接 接收事件」并保存 → 点「添加事件」搜索 im.message.receive_v1 添加（无需公网 IP）",
  "settings.feishu.guide_6": "6. 同页切到「回调配置」（注意：事件配置和回调配置是两个独立 Tab，订阅方式要各自设置一次）→ 点「订阅方式」选「使用 长连接 接收回调」并保存 → 点「添加回调」→ 分类「卡片」→ 勾选「卡片回传交互 card.action.trigger」→ 添加。切勿选「消息卡片回传交互（旧）card.action.trigger_v1」，否则卡片按钮点了没反应",
  "settings.feishu.guide_7": "7. 左侧「版本管理与发布」→「创建版本」→ 填「应用版本号 / 更新说明」→「可用范围」把自己加进去 → 提交企业管理员审核。页面提示「应用发布后，当前配置方可生效」，不发布前面全白配",
  "settings.feishu.guide_8": "8. 接收方获取（三步）：① 在本页面勾选「启用飞书通知」、填 App ID / App Secret（改完自动生效，无需手动保存）；② 打开飞书，在顶部搜索框搜应用名「sinocode用」进入单聊，给机器人发任意一条消息；③ 回到本页面，在「接收方」旁点「读取最近发消息的用户」——会自动填入你的 open_id（ou_ 开头）。群 chat_id（oc_ 开头）同样先 @机器人发一条消息，再读取即可",
  "settings.feishu.fill_open_id": "读取最近发消息的用户",
  "settings.feishu.fill_open_id_hint": "先在飞书给机器人发一条消息，再点此按钮",
  "settings.feishu.fill_open_id_empty": "还没收到过消息。排查清单：① 已勾选「启用飞书通知」吗？② 应用已在「版本管理与发布」发布生效吗（页面提示「配置生效需应用发布」）？③ 你的账号在应用「可用范围」里吗？④ 机器人已添加到目标群吗？全部确认后，先在飞书里给机器人发一条消息，再点此按钮",
  "settings.feishu.fill_open_id_not_connected": "长连接未启动。请先勾选「启用飞书通知」并填好 App ID / App Secret，稍等几秒让配置自动生效后再试",
  "settings.feishu.fill_open_id_done": "已填入 open_id：",


  // 输入区
  "chat.send": "发送消息",
  "chat.send.tooltip": "发送消息 (Ctrl+Enter)",
  "chat.stop_generation": "停止生成",
  "chat.enter_message": "请输入消息内容",
  "chat.input.placeholder": "输入消息...（Enter发送，Shift+Enter换行，粘贴图像以附加，/输入命令，@触发引用补全）",
  "chat.images_attached": "张图像已附加",
  "chat.remove_image": "移除图像",
  "chat.paste_image": "粘贴图像",
  "chat.stop_in_tab": "停止生成",
  "chat.stop_in_tab_tooltip": "当前会话正在生成，点击停止",
  "chat.tab_menu.stop": "停止生成",
  "chat.tab_menu.stop_tooltip": "停止当前会话的生成任务",

  // 审批
  "chat.approval.title": "需要审批的操作：",
  "chat.approval.approve": "允许",
  "chat.approval.whitelist": "加入白名单",
  // v1.0.437：白名单改为按路径模式授权
  "chat.approval.path_pattern_label": "授权范围（留空则对该工具永久放行）",
  "chat.approval.path_pattern_hint": "支持：具体文件（E:/proj/.env）、目录通配（E:/proj/** 放行整个目录）、后缀匹配（*.env）。按分隔符边界匹配，不会误放行 E:/project-x。",
  "chat.approval.confirm_whitelist": "确认加入白名单",
  "chat.approval.cancel": "取消",
  "chat.approval.reject": "拒绝",
  "chat.approval.not_running": "Agent 未运行，无法审批",
  "chat.approval.not_running_reject": "Agent 未运行，无法拒绝",
  "chat.approval.cannot_unblock": "该拒绝无法通过授权解除（安全门优先于授权）",
  "chat.approval.submitted": "已提交审批决定",
  "chat.permission.title": "权限请求：",
  "chat.permission.reason": "拒绝原因",
  "chat.permission.cannot_unblock": "授权无法解除该拒绝（需调整工具本身或安全配置）",

  // 会话管理
  "chat.session.close_running": "Agent 运行中，无法关闭此会话",
  "chat.session.resume_failed": "恢复会话失败",
  "chat.session.create_running": "Agent 运行中，请等待完成或停止后再新建会话",
  "chat.session.create_failed": "创建新会话失败",

  // 回滚
  "chat.rollback.agent_running": "Agent 运行中，无法回滚",
  "chat.rollback.failed": "回滚失败",
  "chat.rollback.tooltip": "点此回退到本轮聊天之前的状态",

  // 复制
  "chat.copy": "复制",
  "chat.copy.tooltip": "复制消息内容",
  "chat.copy.success": "已复制到剪贴板",
  "chat.copy.link": "消息链接已复制",
  "chat.copy-link.tooltip": "复制此消息的跳转链接",

  // #10 索引失效提示
  "repoMap.stale": "检测到项目文件变更，符号索引可能已过期",
  "repoMap.refresh": "刷新索引",
  "repoMap.refreshFailed": "刷新符号索引失败: {err}",
  "repoMap.refreshed": "符号索引已刷新（{files} 个文件，{nodes} 个符号）",
  "repoMap.alreadyRunning": "索引正在后台刷新中，请稍候…",

  // 模型加载
  "chat.model.load_failed": "加载模型列表失败",

  // 发送
  "chat.send.failed": "发送消息失败",
  "chat.approval.failed": "提交审批失败",

  // 任务完成总结
  "chat.summary.done": "任务完成",
  "chat.summary.interrupt": "任务已中断",
  "chat.summary.title": "文件变动",
  "chat.summary.counts": "共 {total} 个文件（修改 {modified} · 新增 {added} · 删除 {deleted}）",
  "chat.summary.countsTotal": "共 {total} 个文件",
  "chat.summary.countsFormat": "共 {total} 个文件（{segments}）",
  "chat.summary.countModified": "修改",
  "chat.summary.countAdded": "新增",
  "chat.summary.countDeleted": "删除",
  "chat.summary.acceptAll": "全部接受",
  "chat.summary.revertAll": "全部还原",
  "chat.summary.revertFile": "还原",
  "chat.summary.revertFileTip": "仅还原此文件的修改",
  "chat.summary.revertedFile": "已还原该文件的修改",
  "chat.summary.revertedAll": "已还原 {count} 个文件的修改",
  "chat.summary.revertFailed": "还原失败",
  "chat.summary.acceptedAll": "已接受全部修改",
  "chat.summary.acceptFailed": "接受修改失败",
  "chat.summary.viewAll": "查看全部",
  "chat.summary.allChangesTitle": "全部文件变动",
  "chat.summary.showRecent": "仅显示最近 {count} 个文件",
  "chat.summary.expand": "展开文件变动列表",
  "chat.summary.collapse": "收起文件变动列表",
  "chat.process.expandTooltip": "展开本轮执行过程（Ctrl+. 切换全部）",
  "chat.process.collapseTooltip": "收起本轮执行过程（Ctrl+. 切换全部）",

  // Settings - 通用
  "settings.title": "设置",
  "settings.close": "关闭",
  "settings.save": "保存",
  "settings.saved": "已保存",
  "settings.saving": "保存中...",
  "settings.load_failed": "加载设置失败",
  "settings.delete_confirm": "确认删除",
  "settings.cancel": "取消",
  "settings.delete": "删除",
  "settings.confirm": "确认",

  // Settings - 标签页
  "settings.tab.model": "模型设置",
  "settings.tab.agent": "Agent 行为",
  "settings.tab.security": "安全与沙箱",
  "settings.tab.tools": "工具浏览器",
  "settings.tab.mcp": "MCP 服务器",
  "settings.tab.plugins": "插件",
  "settings.tab.hooks": "Hooks",
  "settings.tab.server": "服务器",
  "settings.tab.appearance": "外观",
  "settings.tab.project": "项目",
  "settings.tab.update": "更新",
  "settings.tab.feishu": "飞书通知",
  "settings.tab.environment": "环境变量",

  // Settings - Agent 行为
  "settings.agent.auto_lint": "自动 Lint",
  "settings.agent.auto_lint_desc": "文件编辑后自动运行 lint 检查",
  "settings.agent.auto_test": "自动测试",
  "settings.agent.auto_test_desc": "文件编辑后自动运行测试",
  "settings.agent.auto_commit": "自动提交",
  "settings.agent.auto_commit_desc": "任务完成后自动 git commit",
  "settings.agent.auto_fix": "自动修复",
  "settings.agent.auto_fix_desc": "编辑后自动格式化+lint+修复循环",

  // Settings - 外观
  "settings.appearance.theme": "主题",
  "settings.appearance.theme_desc": "应用界面主题",
  "settings.appearance.language": "语言",
  "settings.appearance.language_desc": "应用界面语言",
  "settings.appearance.reasoning_preview_len": "思考折叠预览字符数",
  "settings.appearance.reasoning_preview_len_desc": "思考过程段落折叠时保留的字符数（0 表示不折叠，最大 1000），不建议设置小于 20",
  "settings.appearance.reasoning_preview_len_zero": "不折叠",
  "settings.appearance.collapse_completed_process": "折叠完成任务过程",
  "settings.appearance.collapse_completed_process_desc": "任务完成时自动折叠本轮的工具调用等执行过程，只保留任务完成总结（可点击折叠条随时展开查看，快捷键 Ctrl+. 一键切换全部折叠/展开）。默认开启",

  // 主题选项
  "theme.dark": "深色",
  "theme.light": "浅色",
  "theme.high_contrast": "高对比度",

  // 语言选项
  "language.zh-CN": "简体中文",
  "language.en": "English",

  // Sidebar
  "sidebar.chat": "对话",
  "sidebar.files": "文件",
  "sidebar.search": "搜索",
  "sidebar.git": "Git",
  "sidebar.settings": "设置",
  "sidebar.sessions": "会话历史",
  "sidebar.checkpoints": "检查点",
  "sidebar.plugins": "插件",

  // 通用
  "common.yes": "是",
  "common.no": "否",
  "common.ok": "确定",
  "common.cancel": "取消",
  "common.save": "保存",
  "common.delete": "删除",
  "common.retry": "重试",
  "common.loading": "加载中...",
  "common.error": "错误",
  "common.success": "成功",
  "common.warning": "警告",
  "common.none": "无",

  // 斜杠命令分类
  "slash.category.prompt": "提示",
  "slash.category.workflow": "工作流",
  "slash.category.mode": "模式",
  "slash.category.utility": "实用",
  "slash.category.custom": "自定义",
  "slash.category.session": "会话",
  "slash.category.model": "模型",
  "slash.category.context": "上下文",
  "slash.category.workspace": "工作区",
  "slash.category.config": "配置",
  "slash.category.info": "信息",

  // 命令面板
  "cmd.palette.title": "命令面板",
  "cmd.palette.placeholder": "输入命令名称搜索...",
  "cmd.palette.empty": "无匹配命令",
  "cmd.palette.group.file": "文件",
  "cmd.palette.group.view": "视图",
  "cmd.palette.group.session": "会话",
  "cmd.palette.group.tool": "工具",
  "cmd.palette.group.git": "Git",
  "cmd.palette.open_file": "打开文件",
  "cmd.palette.search_content": "搜索内容",
  "cmd.palette.toggle_file_tree": "切换文件树",
  "cmd.palette.toggle_terminal": "切换终端",
  "cmd.palette.toggle_chat": "切换聊天面板",
  "cmd.palette.toggle_focus_mode": "切换纯交互模式",
  "cmd.palette.toggle_git_panel": "切换 Git 面板",
  "cmd.palette.toggle_dashboard": "切换仪表盘",
  "cmd.palette.toggle_diff_viewer": "切换 Diff 查看器",
  "cmd.palette.toggle_session_history": "会话历史",
  "cmd.palette.toggle_plugin_manager": "插件管理",
  "cmd.palette.toggle_memory_panel": "记忆面板",
  "cmd.palette.toast_history": "提示记录",
  "cmd.palette.toggle_task_tree": "任务树",
  "cmd.palette.open_settings": "打开设置",
  "cmd.palette.command_palette": "命令面板",

  // Diff 查看器模式
  "diff.mode.checkpoints": "检查点",
  "diff.mode.git": "Git Diff",
  "diff.mode.compare": "文件对比",
  "diff.git.no_changes": "工作区无变更",
  "diff.git.refresh": "刷新",
  "diff.compare.file_a": "文件 A",
  "diff.compare.file_b": "文件 B",
  "diff.compare.button": "对比",
  "diff.compare.select_files": "选择两个文件进行对比",
};

export default zhCN;
export type TranslationDict = { [K in keyof typeof zhCN]: string };
