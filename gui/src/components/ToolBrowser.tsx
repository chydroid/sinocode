import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FiLoader, FiRefreshCw, FiTool, FiPlay } from "react-icons/fi";
import { toast } from "./Toast";

//   - list_tools: 列出所有工具（含 risk_level / category / permission_policy）
//   - execute_tool: 手动执行工具（受 AgentMode 白名单限制）
// =============================================================================

interface ToolBrowserEntry {
  name: string;
  description: string;
  parameters: unknown;
  risk_level: string;
  category: string;
  permission_policy: string;
}

const RISK_COLORS: Record<string, string> = {
  High: "text-error",
  Medium: "text-warning",
  Low: "text-success",
};

interface ToolBrowserProps {
  onClose?: () => void;
}

export default function ToolBrowser(_props?: ToolBrowserProps) {
  const [tools, setTools] = useState<ToolBrowserEntry[]>([]);
  const [loading, setLoading] = useState(false);
  const [selectedTool, setSelectedTool] = useState<ToolBrowserEntry | null>(null);
  const [argsText, setArgsText] = useState("{}");
  const [executing, setExecuting] = useState(false);
  const [execResult, setExecResult] = useState<{ success: boolean; result: string } | null>(null);
  const [filter, setFilter] = useState("");
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => { isMountedRef.current = false; };
  }, []);

  const loadTools = useCallback(async () => {
    setLoading(true);
    try {
      // R15-F6: 利用 list_tools 命令（之前未被前端调用）
      const result = await invoke<ToolBrowserEntry[]>("list_tools");
      if (!isMountedRef.current) return;
      setTools(result);
    } catch (e) {
      toast("error", `加载工具列表失败: ${e}`);
    } finally {
      if (isMountedRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadTools();
  }, [loadTools]);

  // 选中工具时，根据 parameters schema 生成默认参数模板
  const handleSelectTool = useCallback((tool: ToolBrowserEntry) => {
    setSelectedTool(tool);
    setExecResult(null);
    // 尝试从 parameters.properties 生成默认值模板
    try {
      const params = tool.parameters as {
        properties?: Record<string, { type?: string; default?: unknown }>;
        required?: string[];
      } | null;
      if (params?.properties) {
        const template: Record<string, unknown> = {};
        for (const [key, schema] of Object.entries(params.properties)) {
          if (schema.default !== undefined) {
            template[key] = schema.default;
          } else if (schema.type === "string") {
            template[key] = "";
          } else if (schema.type === "number" || schema.type === "integer") {
            template[key] = 0;
          } else if (schema.type === "boolean") {
            template[key] = false;
          } else if (schema.type === "array") {
            template[key] = [];
          } else if (schema.type === "object") {
            template[key] = {};
          }
        }
        setArgsText(JSON.stringify(template, null, 2));
      } else {
        setArgsText("{}");
      }
    } catch {
      setArgsText("{}");
    }
  }, []);

  // R15-F6: 手动执行工具（利用 execute_tool 命令）
  const handleExecute = useCallback(async () => {
    if (!selectedTool) return;
    setExecuting(true);
    setExecResult(null);
    let args: unknown;
    try {
      args = JSON.parse(argsText);
    } catch (e) {
      if (!isMountedRef.current) return;
      const parseErr = e instanceof Error ? e.message : String(e);
      setExecResult({ success: false, result: `参数 JSON 格式无效: ${parseErr}` });
      toast("error", `参数 JSON 格式无效: ${parseErr}`);
      if (isMountedRef.current) setExecuting(false);
      return;
    }
    try {
      // 利用 execute_tool 命令（之前未被前端调用，受 AgentMode 白名单限制）
      const result = await invoke<{ success: boolean; result: unknown }>("execute_tool", {
        request: { tool_name: selectedTool.name, arguments: args },
      });
      if (!isMountedRef.current) return;
      setExecResult({
        success: result.success,
        result: typeof result.result === "string"
          ? result.result
          : JSON.stringify(result.result, null, 2),
      });
      if (result.success) {
        toast("success", `工具 ${selectedTool.name} 执行成功`);
      } else {
        toast("warning", `工具 ${selectedTool.name} 执行返回失败状态`);
      }
    } catch (e) {
      if (!isMountedRef.current) return;
      const errMsg = String(e);
      setExecResult({ success: false, result: errMsg });
      toast("error", `执行失败: ${errMsg}`);
    } finally {
      if (isMountedRef.current) setExecuting(false);
    }
  }, [selectedTool, argsText]);

  const filteredTools = filter.trim()
    ? tools.filter((t) =>
        t.name.toLowerCase().includes(filter.toLowerCase()) ||
        t.description.toLowerCase().includes(filter.toLowerCase()) ||
        t.category.toLowerCase().includes(filter.toLowerCase())
      )
    : tools;

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div>
          <h3 className="text-sm font-medium text-text">工具浏览器</h3>
          <p className="text-xs text-text-tertiary mt-0.5">
            查看所有已注册工具的定义，手动执行工具用于测试（受当前 AgentMode 白名单限制）
          </p>
        </div>
        <button
          onClick={loadTools}
          disabled={loading}
          className="flex items-center gap-1 px-3 py-1 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
        >
          {loading ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiRefreshCw className="w-3 h-3" />}
          刷新
        </button>
      </div>

      <div className="flex gap-3" style={{ minHeight: "400px" }}>
        {/* 左侧：工具列表 */}
        <div className="w-72 flex flex-col border border-border rounded">
          <div className="p-2 border-b border-border">
            <input
              type="text"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="搜索工具名称/描述/分类..."
              className="input w-full text-xs"
            />
          </div>
          <div className="flex-1 overflow-y-auto">
            {loading && tools.length === 0 ? (
              <div className="p-3 text-xs text-text-tertiary text-center">加载中...</div>
            ) : filteredTools.length === 0 ? (
              <div className="p-3 text-xs text-text-tertiary text-center">
                {filter ? "无匹配工具" : "暂无工具"}
              </div>
            ) : (
              <ul>
                {filteredTools.map((tool) => (
                  <li
                    key={tool.name}
                    onClick={() => handleSelectTool(tool)}
                    className={`px-3 py-2 cursor-pointer border-b border-border/50 text-xs ${
                      selectedTool?.name === tool.name
                        ? "bg-accent/10"
                        : "hover:bg-surface-hover"
                    }`}
                  >
                    <div className="flex items-center gap-2">
                      <span className="font-mono font-medium text-text truncate flex-1">
                        {tool.name}
                      </span>
                      {tool.risk_level && RISK_COLORS[tool.risk_level] && (
                        <span className={`text-[10px] font-semibold ${RISK_COLORS[tool.risk_level]}`}>
                          {tool.risk_level}
                        </span>
                      )}
                    </div>
                    <div className="text-text-tertiary truncate mt-0.5">{tool.description}</div>
                    {tool.category && (
                      <span className="inline-block mt-0.5 px-1 py-0.5 bg-surface-active rounded text-[10px] text-text-tertiary">
                        {tool.category}
                      </span>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </div>
        </div>

        {/* 右侧：工具详情和执行 */}
        <div className="flex-1 flex flex-col border border-border rounded">
          {selectedTool ? (
            <>
              <div className="p-3 border-b border-border">
                <div className="flex items-center gap-2 mb-1">
                  <FiTool className="w-4 h-4 text-accent" />
                  <span className="font-mono text-sm font-medium text-text">
                    {selectedTool.name}
                  </span>
                  {selectedTool.risk_level && (
                    <span className={`text-[10px] px-1.5 py-0.5 rounded ${
                      selectedTool.risk_level === "High"
                        ? "bg-error/15 text-error"
                        : selectedTool.risk_level === "Medium"
                        ? "bg-warning/15 text-warning"
                        : "bg-success/15 text-success"
                    }`}>
                      风险: {selectedTool.risk_level}
                    </span>
                  )}
                </div>
                <p className="text-xs text-text-secondary">{selectedTool.description}</p>
                <div className="flex gap-3 mt-1 text-[10px] text-text-tertiary">
                  {selectedTool.category && <span>分类: {selectedTool.category}</span>}
                  {selectedTool.permission_policy && <span>权限: {selectedTool.permission_policy}</span>}
                </div>
              </div>

              <div className="p-3 border-b border-border">
                <div className="text-xs text-text-tertiary mb-1">参数 (JSON)</div>
                <textarea
                  value={argsText}
                  onChange={(e) => setArgsText(e.target.value)}
                  rows={8}
                  className="input w-full font-mono text-xs resize-none"
                  spellCheck={false}
                />
              </div>

              <div className="p-3 border-b border-border">
                <button
                  onClick={handleExecute}
                  disabled={executing}
                  className="flex items-center gap-1 px-3 py-1.5 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
                >
                  {executing ? (
                    <FiLoader className="w-3 h-3 animate-spin" />
                  ) : (
                    <FiPlay className="w-3 h-3" />
                  )}
                  执行工具
                </button>
              </div>

              {execResult && (
                <div className="flex-1 p-3 overflow-auto">
                  <div className="text-xs text-text-tertiary mb-1">
                    执行结果 ({execResult.success ? "成功" : "失败"})
                  </div>
                  <pre className={`text-xs p-2 rounded overflow-auto ${
                    execResult.success
                      ? "bg-success/10 text-text"
                      : "bg-error/10 text-error"
                  }`}>
                    <code>{execResult.result}</code>
                  </pre>
                </div>
              )}
            </>
          ) : (
            <div className="flex-1 flex items-center justify-center text-xs text-text-tertiary">
              ← 选择一个工具查看详情并手动执行
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
