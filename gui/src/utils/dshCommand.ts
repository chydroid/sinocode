// DSH 插件命令识别（与后端 sinocode_plugins::parse_dsh_command 的认领口径一致）：
// 输入前两个词为 `dsh plugin`（大小写不敏感，可带前导 `/`）即视为命令。
// 凡「斜杠=命令、非斜杠=聊天」的前端守卫，都要把 dsh 命令同样视为命令——
// 否则生成中 dsh 文本会被当聊天插话发给模型，或被当成任务描述写进会话标题。
// 只做认领判定，不解析子命令；解析与执行都在后端。
export function isDshCommand(text: string): boolean {
  const trimmed = text.trim().replace(/^\//, "").trimStart();
  const words = trimmed.split(/\s+/);
  return (
    words.length >= 2 &&
    words[0].toLowerCase() === "dsh" &&
    words[1].toLowerCase() === "plugin"
  );
}

// 统一的「本地命令」判定：斜杠命令或 dsh 命令。端上操作，不能插话给模型、
// 也不当作会话标题来源。
export function isLocalCommand(text: string): boolean {
  const trimmed = text.trimStart();
  return trimmed.startsWith("/") || isDshCommand(text);
}