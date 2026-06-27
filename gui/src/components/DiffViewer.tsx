import React, { useEffect, useState, useCallback } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from './Toast';

// =============================================================================
// 类型定义（与后端 DTO 对应）
// =============================================================================

interface CheckpointMetaDto {
  id: string;
  description: string;
  trigger: string;
  affectedFiles: string[];
  createdAt: string;
  fileCount: number;
}

interface FileDiffDto {
  path: string;
  diffType: string;
  patch: string;
  linesAdded: number;
  linesRemoved: number;
}

interface CheckpointDiffDto {
  changedFiles: FileDiffDto[];
  totalLinesAdded: number;
  totalLinesRemoved: number;
}

interface RewindResultDto {
  success: boolean;
  checkpointId: string;
  restoredFiles: string[];
  deletedFiles: string[];
  message: string;
}

// =============================================================================
// DiffViewer 组件
// =============================================================================

export const DiffViewer: React.FC = () => {
  const [checkpoints, setCheckpoints] = useState<CheckpointMetaDto[]>([]);
  const [selectedCheckpoint, setSelectedCheckpoint] = useState<string | null>(null);
  const [diff, setDiff] = useState<CheckpointDiffDto | null>(null);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [rewinding, setRewinding] = useState(false);

  // 加载检查点列表
  const loadCheckpoints = useCallback(async () => {
    setLoading(true);
    try {
      const result = await invoke<CheckpointMetaDto[]>('list_checkpoints');
      setCheckpoints(result);
    } catch (e) {
      toast('error', `加载检查点失败: ${e}`);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    loadCheckpoints();
  }, [loadCheckpoints]);

  // 选中检查点时加载 diff
  useEffect(() => {
    if (!selectedCheckpoint) {
      setDiff(null);
      return;
    }
    (async () => {
      setLoading(true);
      try {
        const result = await invoke<CheckpointDiffDto>('diff_with_current', {
          checkpointId: selectedCheckpoint,
        });
        setDiff(result);
        setSelectedFile(result.changedFiles[0]?.path ?? null);
      } catch (e) {
        toast('error', `获取 diff 失败: ${e}`);
        setDiff(null);
      } finally {
        setLoading(false);
      }
    })();
  }, [selectedCheckpoint]);

  // 回滚到指定检查点
  const handleRewind = useCallback(
    async (checkpointId: string) => {
      if (!confirm(`确定要回滚到此检查点吗？此操作会恢复文件到检查点时的状态。`)) {
        return;
      }
      setRewinding(true);
      try {
        const result = await invoke<RewindResultDto>('rewind_checkpoint', {
          checkpointId,
        });
        toast('success', result.message);
        // 重新加载检查点列表
        await loadCheckpoints();
        setSelectedCheckpoint(null);
      } catch (e) {
        toast('error', `回滚失败: ${e}`);
      } finally {
        setRewinding(false);
      }
    },
    [loadCheckpoints],
  );

  // 回滚到上一个检查点
  const handleRewindLast = useCallback(async () => {
    if (!confirm('确定要回滚到上一个检查点吗？')) {
      return;
    }
    setRewinding(true);
    try {
      const result = await invoke<RewindResultDto>('rewind_last_checkpoint');
      toast('success', result.message);
      await loadCheckpoints();
      setSelectedCheckpoint(null);
    } catch (e) {
      toast('error', `回滚失败: ${e}`);
    } finally {
      setRewinding(false);
    }
  }, [loadCheckpoints]);

  const selectedFileDiff = diff?.changedFiles.find((f) => f.path === selectedFile);

  return (
    <div className="flex flex-col h-full bg-[#1e1e1e] text-gray-200">
      {/* 顶部工具栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-gray-700 bg-[#252526]">
        <h2 className="text-sm font-semibold">检查点 & Diff</h2>
        <div className="flex gap-2">
          <button
            onClick={loadCheckpoints}
            disabled={loading}
            className="px-2 py-1 text-xs bg-blue-600 hover:bg-blue-700 disabled:opacity-50 rounded text-white"
          >
            {loading ? '⟳' : '↻ 刷新'}
          </button>
          <button
            onClick={handleRewindLast}
            disabled={rewinding || checkpoints.length === 0}
            className="px-2 py-1 text-xs bg-orange-600 hover:bg-orange-700 disabled:opacity-50 rounded text-white"
          >
            {rewinding ? '⏳' : '↶ 回滚上次'}
          </button>
        </div>
      </div>

      <div className="flex flex-1 overflow-hidden">
        {/* 左侧：检查点列表 */}
        <div className="w-64 border-r border-gray-700 overflow-y-auto bg-[#252526]">
          {checkpoints.length === 0 ? (
            <div className="p-3 text-xs text-gray-500 text-center">
              {loading ? '加载中...' : '暂无检查点'}
              <div className="mt-2 text-gray-600">
                发送消息让 Agent 修改文件后会自动创建检查点
              </div>
            </div>
          ) : (
            <ul className="py-1">
              {checkpoints.map((cp) => (
                <li
                  key={cp.id}
                  onClick={() => setSelectedCheckpoint(cp.id)}
                  className={`px-3 py-2 cursor-pointer text-xs border-l-2 ${
                    selectedCheckpoint === cp.id
                      ? 'bg-blue-600/20 border-blue-500'
                      : 'border-transparent hover:bg-gray-700/50'
                  }`}
                >
                  <div className="font-medium truncate">{cp.description || '(无描述)'}</div>
                  <div className="flex items-center gap-2 mt-1 text-gray-500">
                    <span>{new Date(cp.createdAt).toLocaleString()}</span>
                    <span className="px-1 bg-gray-700 rounded">{cp.fileCount} 文件</span>
                  </div>
                  <div className="text-gray-600 mt-0.5">{cp.trigger}</div>
                </li>
              ))}
            </ul>
          )}
        </div>

        {/* 右侧：diff 内容 */}
        <div className="flex-1 flex flex-col overflow-hidden">
          {diff ? (
            <>
              {/* diff 摘要栏 */}
              <div className="flex items-center gap-4 px-3 py-1.5 text-xs border-b border-gray-700 bg-[#2d2d2d]">
                <span className="text-green-400">+{diff.totalLinesAdded}</span>
                <span className="text-red-400">-{diff.totalLinesRemoved}</span>
                <span className="text-gray-500">{diff.changedFiles.length} 个文件变更</span>
                <button
                  onClick={() => selectedCheckpoint && handleRewind(selectedCheckpoint)}
                  disabled={rewinding}
                  className="ml-auto px-2 py-0.5 bg-orange-600 hover:bg-orange-700 disabled:opacity-50 rounded text-white"
                >
                  {rewinding ? '⏳ 回滚中' : '↶ 回滚到此点'}
                </button>
              </div>

              <div className="flex flex-1 overflow-hidden">
                {/* 文件列表 */}
                <div className="w-56 border-r border-gray-700 overflow-y-auto bg-[#252526]">
                  <ul className="py-1">
                    {diff.changedFiles.map((f) => (
                      <li
                        key={f.path}
                        onClick={() => setSelectedFile(f.path)}
                        className={`px-3 py-1.5 cursor-pointer text-xs flex items-center justify-between ${
                          selectedFile === f.path
                            ? 'bg-blue-600/20'
                            : 'hover:bg-gray-700/50'
                        }`}
                      >
                        <span className="truncate" title={f.path}>
                          {getDiffTypeIcon(f.diffType)} {f.path}
                        </span>
                        <span className="flex gap-1 ml-1 shrink-0">
                          {f.linesAdded > 0 && (
                            <span className="text-green-400">+{f.linesAdded}</span>
                          )}
                          {f.linesRemoved > 0 && (
                            <span className="text-red-400">-{f.linesRemoved}</span>
                          )}
                        </span>
                      </li>
                    ))}
                  </ul>
                </div>

                {/* patch 内容 */}
                <div className="flex-1 overflow-auto">
                  {selectedFileDiff ? (
                    <DiffPatchView patch={selectedFileDiff.patch} />
                  ) : (
                    <div className="p-4 text-xs text-gray-500">选择一个文件查看 diff</div>
                  )}
                </div>
              </div>
            </>
          ) : (
            <div className="flex-1 flex items-center justify-center text-xs text-gray-500">
              {loading ? '加载中...' : '← 选择一个检查点查看 diff'}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

// =============================================================================
// Diff Patch 渲染子组件
// =============================================================================

const DiffPatchView: React.FC<{ patch: string }> = ({ patch }) => {
  if (!patch) {
    return <div className="p-4 text-xs text-gray-500">（无 diff 内容）</div>;
  }

  const lines = patch.split('\n');

  return (
    <pre className="text-xs font-mono leading-relaxed">
      {lines.map((line, idx) => {
        let className = 'text-gray-300 px-3 ';
        if (line.startsWith('+++') || line.startsWith('---')) {
          className += 'bg-purple-900/30 text-purple-300';
        } else if (line.startsWith('@@')) {
          className += 'bg-blue-900/30 text-blue-300';
        } else if (line.startsWith('+')) {
          className += 'bg-green-900/20 text-green-400';
        } else if (line.startsWith('-')) {
          className += 'bg-red-900/20 text-red-400';
        } else if (line.startsWith('diff ')) {
          className += 'bg-yellow-900/30 text-yellow-300 font-bold';
        }

        return (
          <div key={idx} className={className}>
            {line || ' '}
          </div>
        );
      })}
    </pre>
  );
};

// =============================================================================
// 辅助函数
// =============================================================================

function getDiffTypeIcon(diffType: string): string {
  switch (diffType) {
    case 'Added':
      return '🟢';
    case 'Modified':
      return '🟡';
    case 'Deleted':
      return '🔴';
    default:
      return '⚪';
  }
}
