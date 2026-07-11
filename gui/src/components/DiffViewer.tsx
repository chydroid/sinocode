import React, { useEffect, useState, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from './Toast';
import { ConfirmDialog } from './ConfirmDialog';
import { useI18n } from '../i18n';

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

interface FileChangeInfo {
  path: string;
  status: string;
}

type DiffMode = 'checkpoints' | 'git' | 'compare';

// =============================================================================
// DiffViewer 组件
// =============================================================================

export const DiffViewer: React.FC = () => {
  const { t } = useI18n();
  const [mode, setMode] = useState<DiffMode>('checkpoints');

  return (
    <div className="flex flex-col h-full bg-[#1e1e1e] text-gray-200">
      {/* 顶部模式切换 Tab */}
      <div className="flex items-center px-3 py-1.5 border-b border-gray-700 bg-[#252526]">
        {(['checkpoints', 'git', 'compare'] as DiffMode[]).map((m) => (
          <button
            key={m}
            onClick={() => setMode(m)}
            className={`px-3 py-1 text-xs rounded-t mr-1 transition-colors ${
              mode === m
                ? 'bg-[#1e1e1e] text-white border-t border-l border-r border-gray-700'
                : 'text-gray-400 hover:text-gray-200 hover:bg-gray-700/50'
            }`}
          >
            {t(`diff.mode.${m}`)}
          </button>
        ))}
      </div>

      {/* 模式内容 */}
      {mode === 'checkpoints' && <CheckpointMode />}
      {mode === 'git' && <GitDiffMode />}
      {mode === 'compare' && <CompareFilesMode />}
    </div>
  );
};

// =============================================================================
// 模式 1：检查点模式（原有功能）
// =============================================================================

const CheckpointMode: React.FC = () => {
  const [checkpoints, setCheckpoints] = useState<CheckpointMetaDto[]>([]);
  const [selectedCheckpoint, setSelectedCheckpoint] = useState<string | null>(null);
  const [diff, setDiff] = useState<CheckpointDiffDto | null>(null);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [rewinding, setRewinding] = useState(false);
  const [confirmAction, setConfirmAction] = useState<
    | { type: 'rewind'; checkpointId: string }
    | { type: 'rewindLast' }
    | null
  >(null);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  const loadCheckpoints = useCallback(async () => {
    setLoading(true);
    try {
      const result = await invoke<CheckpointMetaDto[]>('list_checkpoints');
      if (!isMountedRef.current) return;
      setCheckpoints(result);
    } catch (e) {
      toast('error', `加载检查点失败: ${e}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    loadCheckpoints();
  }, [loadCheckpoints]);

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
        if (!isMountedRef.current) return;
        setDiff(result);
        setSelectedFile(result.changedFiles[0]?.path ?? null);
      } catch (e) {
        toast('error', `获取 diff 失败: ${e}`);
        if (!isMountedRef.current) return;
        setDiff(null);
      } finally {
        if (isMountedRef.current) {
          setLoading(false);
        }
      }
    })();
  }, [selectedCheckpoint]);

  const executeConfirmedAction = useCallback(async () => {
    if (!confirmAction) return;
    setConfirmAction(null);
    setRewinding(true);
    try {
      const result = await invoke<RewindResultDto>(
        confirmAction.type === 'rewind' ? 'rewind_checkpoint' : 'rewind_last_checkpoint',
        confirmAction.type === 'rewind' ? { checkpointId: confirmAction.checkpointId } : {},
      );
      toast('success', result.message);
      await loadCheckpoints();
      setSelectedCheckpoint(null);
    } catch (e) {
      toast('error', `回滚失败: ${e}`);
    } finally {
      setRewinding(false);
    }
  }, [confirmAction, loadCheckpoints]);

  const handleRewind = useCallback((checkpointId: string) => {
    setConfirmAction({ type: 'rewind', checkpointId });
  }, []);

  const handleRewindLast = useCallback(() => {
    setConfirmAction({ type: 'rewindLast' });
  }, []);

  const selectedFileDiff = diff?.changedFiles.find((f) => f.path === selectedFile);

  const confirmMessage = (() => {
    switch (confirmAction?.type) {
      case 'rewind':
        return '确定要回滚到此检查点吗？此操作会恢复文件到检查点时的状态。';
      case 'rewindLast':
        return '确定要回滚到上一个检查点吗？';
      default:
        return '';
    }
  })();

  return (
    <>
      {/* 工具栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-gray-700 bg-[#252526]">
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

      <ConfirmDialog
        open={!!confirmAction}
        title="确认回滚"
        message={confirmMessage}
        confirmLabel="回滚"
        cancelLabel="取消"
        variant="danger"
        onConfirm={executeConfirmedAction}
        onCancel={() => setConfirmAction(null)}
      />
    </>
  );
};

// =============================================================================
// 模式 2：Git Diff 模式
// =============================================================================

const GitDiffMode: React.FC = () => {
  const { t } = useI18n();
  const [files, setFiles] = useState<FileChangeInfo[]>([]);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [patch, setPatch] = useState<string>('');
  const [loading, setLoading] = useState(false);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  const loadFiles = useCallback(async () => {
    setLoading(true);
    try {
      const result = await invoke<FileChangeInfo[]>('git_diff_files');
      if (!isMountedRef.current) return;
      setFiles(result);
      // 自动选中第一个文件
      if (result.length > 0 && !selectedFile) {
        setSelectedFile(result[0].path);
      }
    } catch (e) {
      toast('error', `加载变更文件失败: ${e}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, [selectedFile]);

  useEffect(() => {
    loadFiles();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 加载选中文件的 diff
  useEffect(() => {
    if (!selectedFile) {
      setPatch('');
      return;
    }
    (async () => {
      setLoading(true);
      try {
        const result = await invoke<string>('git_diff', { file: selectedFile });
        if (!isMountedRef.current) return;
        setPatch(result);
      } catch (e) {
        toast('error', `获取 diff 失败: ${e}`);
        if (!isMountedRef.current) return;
        setPatch('');
      } finally {
        if (isMountedRef.current) {
          setLoading(false);
        }
      }
    })();
  }, [selectedFile]);

  return (
    <div className="flex flex-1 overflow-hidden">
      {/* 左侧：变更文件列表 */}
      <div className="w-64 border-r border-gray-700 overflow-y-auto bg-[#252526]">
        <div className="flex items-center justify-between px-3 py-2 border-b border-gray-700">
          <span className="text-xs text-gray-400">
            {files.length > 0 ? `${files.length} 个文件变更` : t('diff.git.no_changes')}
          </span>
          <button
            onClick={loadFiles}
            disabled={loading}
            className="px-2 py-0.5 text-xs bg-blue-600 hover:bg-blue-700 disabled:opacity-50 rounded text-white"
          >
            {t('diff.git.refresh')}
          </button>
        </div>
        {files.length === 0 ? (
          <div className="p-3 text-xs text-gray-500 text-center">
            {loading ? '加载中...' : t('diff.git.no_changes')}
          </div>
        ) : (
          <ul className="py-1">
            {files.map((f) => (
              <li
                key={f.path}
                onClick={() => setSelectedFile(f.path)}
                className={`px-3 py-1.5 cursor-pointer text-xs flex items-center gap-2 ${
                  selectedFile === f.path
                    ? 'bg-blue-600/20'
                    : 'hover:bg-gray-700/50'
                }`}
              >
                <span className="text-xs font-mono w-6 shrink-0 text-gray-400">
                  {getGitStatusIcon(f.status)}
                </span>
                <span className="truncate" title={f.path}>
                  {f.path}
                </span>
              </li>
            ))}
          </ul>
        )}
      </div>

      {/* 右侧：patch 内容 */}
      <div className="flex-1 overflow-auto">
        {patch ? (
          <DiffPatchView patch={patch} />
        ) : (
          <div className="p-4 text-xs text-gray-500">
            {loading ? '加载中...' : '← 选择一个文件查看 diff'}
          </div>
        )}
      </div>
    </div>
  );
};

// =============================================================================
// 模式 3：文件对比模式
// =============================================================================

const CompareFilesMode: React.FC = () => {
  const { t } = useI18n();
  const [fileA, setFileA] = useState('');
  const [fileB, setFileB] = useState('');
  const [patch, setPatch] = useState('');
  const [loading, setLoading] = useState(false);

  const handleCompare = useCallback(async () => {
    if (!fileA.trim() || !fileB.trim()) {
      toast('warning', t('diff.compare.select_files'));
      return;
    }
    setLoading(true);
    setPatch('');
    try {
      const result = await invoke<string>('compare_files', {
        fileA: fileA.trim(),
        fileB: fileB.trim(),
      });
      setPatch(result);
    } catch (e) {
      toast('error', `对比失败: ${e}`);
    } finally {
      setLoading(false);
    }
  }, [fileA, fileB, t]);

  return (
    <div className="flex flex-1 flex-col overflow-hidden">
      {/* 输入区 */}
      <div className="flex items-center gap-2 px-3 py-2 border-b border-gray-700 bg-[#252526]">
        <input
          type="text"
          value={fileA}
          onChange={(e) => setFileA(e.target.value)}
          placeholder={t('diff.compare.file_a')}
          className="flex-1 px-2 py-1 text-xs bg-[#1e1e1e] text-gray-200 border border-gray-600 rounded outline-none focus:border-blue-500"
        />
        <span className="text-gray-500 text-xs">vs</span>
        <input
          type="text"
          value={fileB}
          onChange={(e) => setFileB(e.target.value)}
          placeholder={t('diff.compare.file_b')}
          className="flex-1 px-2 py-1 text-xs bg-[#1e1e1e] text-gray-200 border border-gray-600 rounded outline-none focus:border-blue-500"
        />
        <button
          onClick={handleCompare}
          disabled={loading}
          className="px-3 py-1 text-xs bg-blue-600 hover:bg-blue-700 disabled:opacity-50 rounded text-white"
        >
          {loading ? '⏳' : t('diff.compare.button')}
        </button>
      </div>

      {/* patch 内容 */}
      <div className="flex-1 overflow-auto">
        {patch ? (
          <DiffPatchView patch={patch} />
        ) : (
          <div className="p-4 text-xs text-gray-500">
            {t('diff.compare.select_files')}
          </div>
        )}
      </div>
    </div>
  );
};

// =============================================================================
// Diff Patch 渲染子组件
// =============================================================================

const DiffPatchView = React.memo(function DiffPatchView({ patch }: { patch: string }) {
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
});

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

function getGitStatusIcon(status: string): string {
  switch (status[0]) {
    case 'A':
      return 'A';
    case 'M':
      return 'M';
    case 'D':
      return 'D';
    case 'R':
      return 'R';
    case 'C':
      return 'C';
    default:
      return '?';
  }
}
