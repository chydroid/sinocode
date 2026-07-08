// English translations
import type { TranslationDict } from "./zh-CN";

const en: TranslationDict = {
  // ChatPanel
  "chat.title": "AI Assistant",
  "chat.placeholder": "Ask the AI assistant",
  "chat.send.hint": "Ctrl+Enter to send",
  "chat.thinking": "Thinking...",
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
  "chat.tool.success": "Done",
  "chat.tool.error": "Failed",
  "chat.tool.input": "Input:",

  // Input area
  "chat.send": "Send message",
  "chat.send.tooltip": "Send message (Ctrl+Enter)",
  "chat.stop_generation": "Stop generation",
  "chat.enter_message": "Please enter a message",
  "chat.input.placeholder": "Type a message... (Ctrl+Enter to send, paste images to attach, @ for references)",
  "chat.images_attached": "images attached",
  "chat.remove_image": "Remove image",
  "chat.paste_image": "Paste image",

  // Approval
  "chat.approval.title": "Operations requiring approval:",
  "chat.approval.approve": "Approve",
  "chat.approval.reject": "Reject",
  "chat.approval.not_running": "Agent not running, cannot approve",
  "chat.approval.not_running_reject": "Agent not running, cannot reject",

  // Session management
  "chat.session.close_running": "Agent is running, cannot close this session",
  "chat.session.resume_failed": "Failed to resume session",
  "chat.session.create_running": "Agent is running, please wait or stop before creating a new session",
  "chat.session.create_failed": "Failed to create new session",

  // Rollback
  "chat.rollback.agent_running": "Agent is running, cannot rollback",
  "chat.rollback.failed": "Rollback failed",

  // Model loading
  "chat.model.load_failed": "Failed to load model list",

  // Send
  "chat.send.failed": "Failed to send message",
  "chat.approval.failed": "Failed to submit approval",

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
  "settings.tab.mcp": "MCP Servers",
  "settings.tab.hooks": "Hooks",
  "settings.tab.server": "Server",
  "settings.tab.appearance": "Appearance",
  "settings.tab.project": "Project",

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
};

export default en;
