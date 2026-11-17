// English translations
import type { TranslationDict } from "./zh-CN";

const en: TranslationDict = {
  // ChatPanel
  "chat.title": "AI Assistant",
  "chat.placeholder": "Ask the AI assistant",
  "chat.send.hint": "Ctrl+Enter to send",
  "chat.thinking": "Thinking...",
  "chat.review.running": "Auto-reviewing: {dimension} ({index}). Finishing soon...",
  "chat.new_session": "New Chat",
  "chat.new_session_short": "New Session",
  "chat.restored_session": "Restored Session",
  "chat.empty_session": "New Session",

  // Replay
  "chat.replay": "Replay",
  "chat.replay.tooltip": "Replay event history",
  "chat.replay.progress": "Replaying",
  "chat.replay.stop": "Stop",
  "chat.replay.stop_tooltip": "Stop replay",
  "chat.replay.no_events": "No events to replay",
  "chat.replay.agent_running": "Agent is running, cannot start replay",
  "chat.replay.in_progress": "Replay in progress, please stop first",
  "chat.replay.speed": "Replay speed",

  // Session tab right-click export
  "chat.export.title": "Export: {title}",
  "chat.export.html": "Export as HTML",
  "chat.export.markdown": "Export as Markdown",
  "chat.export.done": "Session exported",
  "chat.export.failed": "Failed to export session",
  "chat.export.empty": "This session has no messages to export",

  // Conversation history (second row dropdown)
  "chat.history": "Conversation History",
  "chat.history.empty": "No history yet",
  "chat.history.messages": "msgs",
  "chat.history.load_failed": "Failed to load history",
  "chat.history.running_blocked": "The current conversation is still running. Stop it before switching sessions.",
  "chat.loading": "Loading...",
  "chat.nav.dots": "Conversation navigation (click to jump)",

  // Accept/Reject
  "chat.accept": "Accept",
  "chat.reject": "Reject & Rollback",
  "chat.accepted": "Accepted",
  "chat.rejected": "Rolled back",
  "chat.accept.tooltip": "Accept this file change",
  "chat.reject.tooltip": "Reject and rollback this file change",

  // Retry
  "chat.retry": "Retry",
  "chat.retry.tooltip": "Retry last message",
  "chat.retry.no_message": "Cannot find message to retry",
  "chat.retry.failed": "Retry failed",

  // Tool calls
  "chat.tool.running": "Running...",
  "chat.tool.subagent_progress": "Parallel subagents",
  "chat.tool.subagent_done": "Done",
  // v1.0.436: post-batch detail header (running state shows "Done")
  "chat.tool.subagent_summary": "Subagent details",
  // v1.0.436: live elapsed seconds for long-running tools, e.g. "Running... 42s"
  "chat.tool.elapsed": "elapsed",
  "chat.tool.success": "Done",
  "chat.tool.error": "Failed",
  "chat.tool.error_reason": "Failure reason: ",
  "chat.tool.retried": "Retried (succeeded)",
  "chat.tool.interrupted": "Interrupted",
  "chat.tool.input": "Input:",
  "chat.tool.streaming_args": "Generating arguments",

  // ask_user interactive card
  "chat.ask_user.title": "Your input is needed",
  "chat.ask_user.empty_question": "(empty question)",
  "chat.ask_user.no_options": "(no options available)",
  "chat.ask_user.custom_placeholder": "Type your answer...",
  "chat.ask_user.submit": "Send",
  "chat.ask_user.answered": "Answered, waiting to continue",
  "chat.ask_user.send_failed": "Failed to send answer",
  "chat.ask_user.confirm": "Confirm",
  "chat.ask_user.cancel": "Cancel",
  "chat.ask_user.editor_placeholder": "Type or edit your answer...",
  // R-v1.0.309: select/confirm two-phase interaction new keys
  "chat.ask_user.selected": "Selected: ",
  "chat.ask_user.note_optional": "Additional note (optional)",
  "chat.ask_user.note_placeholder": "Add any additional context...",
  "chat.ask_user.note_label": "Note",
  "chat.ask_user.back": "← Change selection",
  "chat.ask_user.submit_without_note": "Submit without note",
  "chat.compact.requested": "Compacting context...",

  // R-v1.0.309: Feishu two-way notification
  "settings.feishu.title": "Feishu Two-way Notifications",
  "settings.feishu.enabled": "Enable Feishu notifications",
  "settings.feishu.enabled_desc": "Send Feishu messages when Agent finishes a task or ask_user waits > 30 minutes",
  "settings.feishu.app_id": "App ID",
  "settings.feishu.app_secret": "App Secret",
  "settings.feishu.target": "Recipient (open_id or group chat_id)",
  "settings.feishu.target_hint": "open_id starts with ou_ (personal), chat_id starts with oc_ (group)",
  "settings.feishu.timeout": "ask_user timeout (minutes)",
  "settings.feishu.test_conn": "Test connection",
  "settings.feishu.test_send": "Send test message",
  "settings.feishu.testing": "Testing...",
  "settings.feishu.guide_title": "Feishu Open Platform Setup Steps",
  "settings.feishu.guide_1": "1. Open open.feishu.cn/app → tab \"Custom Apps\" → click \"Create Custom App\"",
  "settings.feishu.guide_2": "2. Left nav \"Credentials & Basic Info\" → \"App Credentials\" block at the top → copy App ID / App Secret into the fields below",
  "settings.feishu.guide_3": "3. Left nav \"Add App Features\" → \"By Capability\" → \"Bot\" → click \"Add\"",
  "settings.feishu.guide_4": "4. Left nav \"Permissions & Scopes\" → search each scope, tick it, then click \"Enable\". Required: im:message (get & send p2p/group messages), im:message.p2p_msg:readonly (read p2p messages sent to the bot); for @bot in groups also add im:message.group_at_msg.include_bot:readonly; to send to groups also add im:chat",
  "settings.feishu.guide_5": "5. Left nav \"Events & Callbacks\" → \"Event Configuration\" → click \"Subscription Mode\" and choose \"Receive events via long connection\", then Save → click \"Add Event\" and search im.message.receive_v1 (no public IP needed)",
  "settings.feishu.guide_6": "6. On the same page switch to the \"Callback Configuration\" tab (note: events and callbacks are two separate tabs, each has its OWN subscription mode) → click \"Subscription Mode\", choose \"Receive callbacks via long connection\", Save → click \"Add Callback\" → category \"Card\" → tick \"Card interactive callback card.action.trigger\". Do NOT pick the legacy \"card.action.trigger_v1\", or card buttons will do nothing",
  "settings.feishu.guide_7": "7. Left nav \"Version Management & Release\" → \"Create Version\" → fill \"App version\" / \"Release notes\" → add yourself to \"Availability\" → submit for admin review. The page states \"configuration takes effect only after the app is released\"",
  "settings.feishu.guide_8": "8. Recipient (3 steps): ① On this page, check \"Enable Feishu notifications\" and fill App ID / App Secret (changes auto-apply, no manual save needed); ② Open Feishu, search the app name \"sinocode用\" in the top search box, enter the DM, and send any message to the bot; ③ Back on this page, click \"Use latest sender\" next to the Recipient field — your open_id (starts with ou_) will be auto-filled. For a group chat_id (starts with oc_), @bot in the group first, then click the same button",
  "settings.feishu.fill_open_id": "Use latest sender",
  "settings.feishu.fill_open_id_hint": "Send a message to the bot in Feishu first, then click",
  "settings.feishu.fill_open_id_empty": "No message received yet. Checklist: ① Is \"Enable Feishu notifications\" checked? ② Is the app released under \"Version Management & Release\" (the page says config only takes effect after release)? ③ Is your account in the app's Availability scope? ④ Is the bot added to the target group? Once all yes, send a message to the bot in Feishu and try again.",
  "settings.feishu.fill_open_id_not_connected": "Long connection not started. Please check \"Enable Feishu notifications\" and fill App ID / App Secret, then wait a few seconds for the config to auto-apply before retrying.",
  "settings.feishu.fill_open_id_done": "open_id filled: ",


  // Input area
  "chat.send": "Send message",
  "chat.send.tooltip": "Send message (Ctrl+Enter)",
  "chat.stop_generation": "Stop generation",
  "chat.enter_message": "Please enter a message",
  "chat.input.placeholder": "Type a message... (Enter to send, Shift+Enter for newline, paste images to attach, / for commands, @ for references)",
  "chat.images_attached": "images attached",
  "chat.remove_image": "Remove image",
  "chat.paste_image": "Paste image",
  "chat.stop_in_tab": "Stop generation",
  "chat.stop_in_tab_tooltip": "Current session is generating, click to stop",
  "chat.tab_menu.stop": "Stop Generation",
  "chat.tab_menu.stop_tooltip": "Stop the current session's generation task",

  // Approval
  "chat.approval.title": "Operations requiring approval:",
  "chat.approval.approve": "Allow",
  "chat.approval.whitelist": "Whitelist",
  // v1.0.437: whitelist is now path-pattern scoped
  "chat.approval.path_pattern_label": "Scope (leave empty to allow this tool permanently)",
  "chat.approval.path_pattern_hint": "Supports: exact file (E:/proj/.env), directory glob (E:/proj/** allows the whole tree), suffix match (*.env). Matches on path-separator boundaries, so E:/project-x is not affected.",
  "chat.approval.confirm_whitelist": "Add to whitelist",
  "chat.approval.cancel": "Cancel",
  "chat.approval.reject": "Reject",
  "chat.approval.not_running": "Agent not running, cannot approve",
  "chat.approval.not_running_reject": "Agent not running, cannot reject",
  "chat.approval.cannot_unblock": "This denial cannot be lifted by approval (safety gates come first)",
  "chat.approval.submitted": "Approval submitted",
  "chat.permission.title": "Permission Request:",
  "chat.permission.reason": "Denial Reason",
  "chat.permission.cannot_unblock": "Approval cannot lift this denial (change the tool or the safety config)",

  // Session management
  "chat.session.close_running": "Agent is running, cannot close this session",
  "chat.session.resume_failed": "Failed to resume session",
  "chat.session.create_running": "Agent is running, please wait or stop before creating a new session",
  "chat.session.create_failed": "Failed to create new session",

  // Rollback
  "chat.rollback.agent_running": "Agent is running, cannot rollback",
  "chat.rollback.failed": "Rollback failed",
  "chat.rollback.tooltip": "Click to roll back to the state before this conversation round",

  // Copy
  "chat.copy": "Copy",
  "chat.copy.tooltip": "Copy message content",
  "chat.copy.success": "Copied to clipboard",
  "chat.copy.link": "Message link copied",
  "chat.copy-link.tooltip": "Copy jump link to this message",

  // #10 Index invalidation
  "repoMap.stale": "Project files changed; the symbol index may be stale",
  "repoMap.refresh": "Refresh index",
  "repoMap.refreshFailed": "Failed to refresh symbol index: {err}",
  "repoMap.refreshed": "Symbol index refreshed ({files} files, {nodes} symbols)",
  "repoMap.alreadyRunning": "Index is refreshing in background…",

  // Model loading
  "chat.model.load_failed": "Failed to load model list",

  // Send
  "chat.send.failed": "Failed to send message",
  "chat.approval.failed": "Failed to submit approval",

  "chat.summary.done": "Task Complete",
  "chat.summary.interrupt": "Task Interrupted",
  "chat.summary.title": "File Changes",
  "chat.summary.counts": "{total} files ({modified} modified · {added} added · {deleted} deleted)",
  "chat.summary.countsTotal": "{total} files",
  "chat.summary.countsFormat": "{total} files ({segments})",
  "chat.summary.countModified": "modified",
  "chat.summary.countAdded": "added",
  "chat.summary.countDeleted": "deleted",
  "chat.summary.acceptAll": "Accept all",
  "chat.summary.revertAll": "Revert all",
  "chat.summary.revertFile": "Revert",
  "chat.summary.revertFileTip": "Revert changes to this file only",
  "chat.summary.revertedFile": "File changes reverted",
  "chat.summary.revertedAll": "Reverted {count} files",
  "chat.summary.revertFailed": "Revert failed",
  "chat.summary.acceptedAll": "All changes accepted",
  "chat.summary.acceptFailed": "Failed to accept changes",
  "chat.summary.viewAll": "View all",
  "chat.summary.allChangesTitle": "All File Changes",
  "chat.summary.showRecent": "Showing only the {count} most recent files",
  "chat.summary.expand": "Expand file changes list",
  "chat.summary.collapse": "Collapse file changes list",
  "chat.process.expandTooltip": "Expand this process (Ctrl+. toggles all)",
  "chat.process.collapseTooltip": "Collapse this process (Ctrl+. toggles all)",

  // Settings - General
  "settings.title": "Settings",
  "settings.close": "Close",
  "settings.save": "Save",
  "settings.saved": "Saved",
  "settings.saving": "Saving...",
  "settings.load_failed": "Failed to load settings",
  "settings.delete_confirm": "Confirm delete",
  "settings.cancel": "Cancel",
  "settings.delete": "Delete",
  "settings.confirm": "Confirm",

  // Settings - Tabs
  "settings.tab.model": "Model",
  "settings.tab.agent": "Agent Behavior",
  "settings.tab.security": "Security & Sandbox",
  "settings.tab.tools": "Tool Browser",
  "settings.tab.mcp": "MCP Servers",
  "settings.tab.plugins": "Plugins",
  "settings.tab.hooks": "Hooks",
  "settings.tab.server": "Server",
  "settings.tab.appearance": "Appearance",
  "settings.tab.project": "Project",
  "settings.tab.update": "Update",
  "settings.tab.feishu": "Feishu Notifications",
  "settings.tab.environment": "Environment",

  // Settings - Agent behavior
  "settings.agent.auto_lint": "Auto Lint",
  "settings.agent.auto_lint_desc": "Automatically run lint after file edits",
  "settings.agent.auto_test": "Auto Test",
  "settings.agent.auto_test_desc": "Automatically run tests after file edits",
  "settings.agent.auto_commit": "Auto Commit",
  "settings.agent.auto_commit_desc": "Automatically git commit after task completion",
  "settings.agent.auto_fix": "Auto Fix",
  "settings.agent.auto_fix_desc": "Auto format + lint + fix loop after edits",

  // Settings - Appearance
  "settings.appearance.theme": "Theme",
  "settings.appearance.theme_desc": "Application UI theme",
  "settings.appearance.language": "Language",
  "settings.appearance.language_desc": "Application UI language",
  "settings.appearance.reasoning_preview_len": "Reasoning Preview Length",
  "settings.appearance.reasoning_preview_len_desc": "Number of characters to keep when collapsing reasoning paragraphs (0 = no collapse, max 1000). Not recommended to set below 20",
  "settings.appearance.reasoning_preview_len_zero": "No collapse",
  "settings.appearance.collapse_completed_process": "Collapse Completed Task Process",
  "settings.appearance.collapse_completed_process_desc": "When a task finishes, its tool calls and execution steps are automatically collapsed, keeping only the completion summary visible (click the bar to expand, or use Ctrl+. to toggle all). On by default",

  // Theme options
  "theme.dark": "Dark",
  "theme.light": "Light",
  "theme.high_contrast": "High Contrast",

  // Language options
  "language.zh-CN": "简体中文",
  "language.en": "English",

  // Sidebar
  "sidebar.chat": "Chat",
  "sidebar.files": "Files",
  "sidebar.search": "Search",
  "sidebar.git": "Git",
  "sidebar.settings": "Settings",
  "sidebar.sessions": "Session History",
  "sidebar.checkpoints": "Checkpoints",
  "sidebar.plugins": "Plugins",

  // Common
  "common.yes": "Yes",
  "common.no": "No",
  "common.ok": "OK",
  "common.cancel": "Cancel",
  "common.save": "Save",
  "common.delete": "Delete",
  "common.retry": "Retry",
  "common.loading": "Loading...",
  "common.error": "Error",
  "common.success": "Success",
  "common.warning": "Warning",
  "common.none": "None",

  // Slash command categories
  "slash.category.prompt": "Prompt",
  "slash.category.workflow": "Workflow",
  "slash.category.mode": "Mode",
  "slash.category.utility": "Utility",
  "slash.category.custom": "Custom",
  "slash.category.session": "Session",
  "slash.category.model": "Model",
  "slash.category.context": "Context",
  "slash.category.workspace": "Workspace",
  "slash.category.config": "Config",
  "slash.category.info": "Info",

  // Command Palette
  "cmd.palette.title": "Command Palette",
  "cmd.palette.placeholder": "Type a command name to search...",
  "cmd.palette.empty": "No matching commands",
  "cmd.palette.group.file": "File",
  "cmd.palette.group.view": "View",
  "cmd.palette.group.session": "Session",
  "cmd.palette.group.tool": "Tools",
  "cmd.palette.group.git": "Git",
  "cmd.palette.open_file": "Open File",
  "cmd.palette.search_content": "Search Content",
  "cmd.palette.toggle_file_tree": "Toggle File Tree",
  "cmd.palette.toggle_terminal": "Toggle Terminal",
  "cmd.palette.toggle_chat": "Toggle Chat Panel",
  "cmd.palette.toggle_focus_mode": "Toggle Focus Mode",
  "cmd.palette.toggle_git_panel": "Toggle Git Panel",
  "cmd.palette.toggle_dashboard": "Toggle Dashboard",
  "cmd.palette.toggle_diff_viewer": "Toggle Diff Viewer",
  "cmd.palette.toggle_session_history": "Session History",
  "cmd.palette.toggle_plugin_manager": "Plugin Manager",
  "cmd.palette.toggle_memory_panel": "Memory Panel",
  "cmd.palette.toast_history": "Notification History",
  "cmd.palette.toggle_task_tree": "Task Tree",
  "cmd.palette.open_settings": "Open Settings",
  "cmd.palette.command_palette": "Command Palette",

  // Diff Viewer modes
  "diff.mode.checkpoints": "Checkpoints",
  "diff.mode.git": "Git Diff",
  "diff.mode.compare": "Compare Files",
  "diff.git.no_changes": "No working tree changes",
  "diff.git.refresh": "Refresh",
  "diff.compare.file_a": "File A",
  "diff.compare.file_b": "File B",
  "diff.compare.button": "Compare",
  "diff.compare.select_files": "Select two files to compare",
};

export default en;
