import React, { useEffect, useState, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast, toastApi, TOAST_DURATION } from './Toast';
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
    <div className="flex flex-col h-full bg-surface text-text">
      {/* 顶部模式切换 Tab */}
      <div className="flex items-center px-3 py-1.5 border-b border-border bg-surface-hover">
        {(['checkpoints', 'git', 'compare'] as DiffMode[]).map((m) => (
          <button
            key={m}
            onClick={() => setMode(m)}
            className={`px-3 py-1 text-xs rounded-t mr-1 transition-colors ${
              mode === m
                ? 'bg-surface text-white border-t border-l border-r border-border'
                : 'text-text-tertiary hover:text-text hover:bg-surface-active/50'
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
  // 检查点对比模式（基于 diff_checkpoints 命令）
  const [compareMode, setCompareMode] = useState(false);
  const [compareFrom, setCompareFrom] = useState<string | null>(null);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  // G2: diff 请求序号守卫。每次 effect 重跑（依赖变化/卸载后重挂载）递增序号，
  // 响应回来时只有 seq 仍是最新才应用，过期响应丢弃，避免旧选择覆盖新选择。
  // 两个 effect 各自独立计数：共享计数会让早退分支误伤另一 effect 的合法请求。
  const diffSeqRef = useRef(0);
  const compareSeqRef = useRef(0);

  const loadCheckpoints = useCallback(async () => {
    setLoading(true);
    try {
      const result = await invoke<CheckpointMetaDto[]>('list_checkpoints');
      if (!isMountedRef.current) return;
      setCheckpoints(result);
    } catch (e) {
      // R16-DEEP-031: 友好的检查点错误提示，区分"未初始化"和其他错误
      const errMsg = String(e);
      if (errMsg.includes('未初始化') || errMsg.includes('not initialized')) {
        toastApi.checkpoint(
          '检查点系统尚未就绪，请先在聊天中发送一条消息以创建会话',
          TOAST_DURATION.extended,
        );
      } else if (errMsg.includes('network') || errMsg.includes('timeout') || errMsg.includes('超时')) {
        toastApi.network('加载检查点列表失败：网络异常，请检查连接后重试', TOAST_DURATION.action);
      } else {
        toastApi.checkpoint(`加载检查点列表失败：${errMsg}`, TOAST_DURATION.action);
      }
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    loadCheckpoints();
  }, [loadCheckpoints]);

  // 普通模式：选中检查点 → 与当前状态 diff
  useEffect(() => {
    const seq = ++diffSeqRef.current;
    if (compareMode || !selectedCheckpoint) {
      if (!compareMode) setDiff(null);
      return;
    }
    (async () => {
      setLoading(true);
      try {
        const result = await invoke<CheckpointDiffDto>('diff_with_current', {
          checkpointId: selectedCheckpoint,
        });
        if (!isMountedRef.current || seq !== diffSeqRef.current) return;
        setDiff(result);
        setSelectedFile(result.changedFiles[0]?.path ?? null);
      } catch (e) {
        if (!isMountedRef.current || seq !== diffSeqRef.current) return;
        toast('error', `获取 diff 失败: ${e}`);
        setDiff(null);
      } finally {
        if (isMountedRef.current && seq === diffSeqRef.current) {
          setLoading(false);
        }
      }
    })();
  }, [selectedCheckpoint, compareMode]);

  // R15-F5: 对比模式 — 选中两个检查点后调用 diff_checkpoints
  useEffect(() => {
    const seq = ++compareSeqRef.current;
    if (!compareMode || !compareFrom || !selectedCheckpoint || compareFrom === selectedCheckpoint) {
      if (compareMode) setDiff(null);
      return;
    }
    (async () => {
      setLoading(true);
      try {
        const result = await invoke<CheckpointDiffDto>('diff_checkpoints', {
          fromId: compareFrom,
          toId: selectedCheckpoint,
        });
        if (!isMountedRef.current || seq !== compareSeqRef.current) return;
        setDiff(result);
        setSelectedFile(result.changedFiles[0]?.path ?? null);
      } catch (e) {
        if (!isMountedRef.current || seq !== compareSeqRef.current) return;
        toast('error', `对比检查点失败: ${e}`);
        setDiff(null);
      } finally {
        if (isMountedRef.current && seq === compareSeqRef.current) {
          setLoading(false);
        }
      }
    })();
  }, [compareMode, compareFrom, selectedCheckpoint]);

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

  // R15-F5: 切换对比模式（避免在 setState updater 中调用其他 setState）
  const handleToggleCompare = useCallback(() => {
    setCompareMode((v) => !v);
  }, []);

  // 对比模式切换时的清理副作用
  useEffect(() => {
    if (compareMode) {
      // 进入对比模式：清空选中，等待用户选择两个检查点
      setSelectedCheckpoint(null);
      setCompareFrom(null);
      setDiff(null);
    } else {
      // 退出对比模式：清空对比来源
      setCompareFrom(null);
    }
  }, [compareMode]);

  // R15-F5: 对比模式下点击检查点的逻辑
  const handleCheckpointClick = useCallback((cpId: string) => {
    if (compareMode) {
      // 对比模式：第一次点击设为 from，第二次点击设为 to
      if (!compareFrom) {
        setCompareFrom(cpId);
        setSelectedCheckpoint(null);
      } else if (compareFrom === cpId) {
        // 再次点击 from 取消
        setCompareFrom(null);
      } else {
        setSelectedCheckpoint(cpId);
      }
    } else {
      setSelectedCheckpoint(cpId);
    }
  }, [compareMode, compareFrom]);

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
      <div className="flex items-center justify-between px-3 py-2 border-b border-border bg-surface-hover">
        <div className="flex gap-2">
          <button
            onClick={loadCheckpoints}
            disabled={loading}
            className="px-2 py-1 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
          >
            {loading ? '⟳' : '↻ 刷新'}
          </button>
          <button
            onClick={handleRewindLast}
            disabled={rewinding || checkpoints.length === 0}
            className="px-2 py-1 text-xs bg-warning/20 text-warning hover:bg-warning/30 disabled:opacity-50 rounded"
          >
            {rewinding ? '⏳' : '↶ 回滚上次'}
          </button>
          {/* R15-F5: 对比两个检查点模式 */}
          <button
            onClick={handleToggleCompare}
            disabled={checkpoints.length < 2}
            className={`px-2 py-1 text-xs rounded disabled:opacity-50 ${
              compareMode
                ? 'bg-purple-600 hover:bg-purple-700 text-white'
                : 'bg-surface-hover hover:bg-accent/20 text-text border border-border'
            }`}
            title="选择两个检查点对比差异"
          >
            {compareMode ? '✓ 对比模式' : '⇄ 对比'}
          </button>
          {compareMode && (
            <span className="text-xs text-purple-400 self-center">
              {compareFrom ? '已选起点，再选终点' : '点击选择起点检查点'}
            </span>
          )}
        </div>
      </div>

      <div className="flex flex-1 overflow-hidden">
        {/* 左侧：检查点列表 */}
        <div className="w-64 border-r border-border overflow-y-auto bg-surface-hover">
          {checkpoints.length === 0 ? (
            <div className="p-3 text-xs text-text-tertiary text-center">
              {loading ? '加载中...' : '暂无检查点'}
              <div className="mt-2 text-text-tertiary">
                发送消息让 Agent 修改文件后会自动创建检查点
              </div>
            </div>
          ) : (
            <ul className="py-1">
              {checkpoints.map((cp) => {
                // R15-F5: 对比模式下高亮 from 检查点
                const isFrom = compareMode && compareFrom === cp.id;
                const isTo = compareMode && selectedCheckpoint === cp.id;
                const isActive = !compareMode && selectedCheckpoint === cp.id;
                return (
                  <li
                    key={cp.id}
                    onClick={() => handleCheckpointClick(cp.id)}
                    onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); handleCheckpointClick(cp.id); } }}
                    tabIndex={0}
                    role="button"
                    className={`px-3 py-2 cursor-pointer text-xs border-l-2 ${
                      isActive
                        ? 'bg-accent/20 border-accent'
                        : isFrom
                        ? 'bg-purple-600/20 border-purple-500'
                        : isTo
                        ? 'bg-purple-600/30 border-purple-400'
                        : 'border-transparent hover:bg-surface-hover'
                    }`}
                  >
                    <div className="font-medium truncate">
                      {isFrom && <span className="text-purple-400 mr-1">[起点]</span>}
                      {isTo && <span className="text-purple-300 mr-1">[终点]</span>}
                      {cp.description || '(无描述)'}
                    </div>
                    <div className="flex items-center gap-2 mt-1 text-text-tertiary">
                      <span>{new Date(cp.createdAt).toLocaleString()}</span>
                      <span className="px-1 bg-surface-active rounded">{cp.fileCount} 文件</span>
                    </div>
                    <div className="text-text-tertiary mt-0.5">{cp.trigger}</div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        {/* 右侧：diff 内容 */}
        <div className="flex-1 flex flex-col overflow-hidden">
          {diff ? (
            <>
              <div className="flex items-center gap-4 px-3 py-1.5 text-xs border-b border-border bg-surface-active">
                <span className="text-success">+{diff.totalLinesAdded}</span>
                <span className="text-error">-{diff.totalLinesRemoved}</span>
                <span className="text-text-tertiary">{diff.changedFiles.length} 个文件变更</span>
                {compareMode && (
                  <span className="text-accent">检查点对比</span>
                )}
                {!compareMode && (
                  <button
                    onClick={() => selectedCheckpoint && handleRewind(selectedCheckpoint)}
                    disabled={rewinding}
                    className="ml-auto px-2 py-0.5 bg-warning/20 text-warning hover:bg-warning/30 disabled:opacity-50 rounded"
                  >
                    {rewinding ? '⏳ 回滚中' : '↶ 回滚到此点'}
                  </button>
                )}
              </div>

              <div className="flex flex-1 overflow-hidden">
                <div className="w-56 border-r border-border overflow-y-auto bg-surface-hover">
                  <ul className="py-1">
                    {diff.changedFiles.map((f) => (
                      <li
                        key={f.path}
                        onClick={() => setSelectedFile(f.path)}
                        onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setSelectedFile(f.path); } }}
                        tabIndex={0}
                        role="button"
                        className={`px-3 py-1.5 cursor-pointer text-xs flex items-center justify-between ${
                          selectedFile === f.path
                            ? 'bg-accent/20'
                            : 'hover:bg-surface-hover'
                        }`}
                      >
                        <span className="truncate" title={f.path}>
                          {getDiffTypeIcon(f.diffType)} {f.path}
                        </span>
                        <span className="flex gap-1 ml-1 shrink-0">
                          {f.linesAdded > 0 && (
                            <span className="text-success">+{f.linesAdded}</span>
                          )}
                          {f.linesRemoved > 0 && (
                            <span className="text-error">-{f.linesRemoved}</span>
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
                    <div className="p-4 text-xs text-text-tertiary">选择一个文件查看 diff</div>
                  )}
                </div>
              </div>
            </>
          ) : (
            <div className="flex-1 flex items-center justify-center text-xs text-text-tertiary">
              {loading ? '加载中...' : compareMode ? '← 选择两个检查点进行对比（先点起点，再点终点）' : '← 选择一个检查点查看 diff'}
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
  // 全量 diff 模式（基于 git_diff_all 命令）
  const [showAllDiff, setShowAllDiff] = useState(false);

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

  // R15-F4: 加载全量 git diff
  const loadAllDiff = useCallback(async () => {
    setLoading(true);
    setShowAllDiff(true);
    setSelectedFile(null);
    setPatch('');
    try {
      const result = await invoke<string>('git_diff_all');
      if (!isMountedRef.current) return;
      setPatch(result);
    } catch (e) {
      toast('error', `获取全量 diff 失败: ${e}`);
      if (!isMountedRef.current) return;
      setPatch('');
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  // 加载选中文件的 diff
  useEffect(() => {
    if (!selectedFile) {
      if (!showAllDiff) setPatch('');
      return;
    }
    setShowAllDiff(false);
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
  }, [selectedFile, showAllDiff]);

  return (
    <div className="flex flex-1 overflow-hidden">
      {/* 左侧：变更文件列表 */}
      <div className="w-64 border-r border-border overflow-y-auto bg-surface-hover">
        <div className="flex items-center justify-between px-3 py-2 border-b border-border">
          <span className="text-xs text-text-tertiary">
            {files.length > 0 ? `${files.length} 个文件变更` : t('diff.git.no_changes')}
          </span>
          <div className="flex items-center gap-1">
            {/* R15-F4: 查看全量变更（利用 git_diff_all） */}
            <button
              onClick={loadAllDiff}
              disabled={loading || files.length === 0}
              className="px-2 py-0.5 text-xs bg-surface-hover hover:bg-accent/20 disabled:opacity-50 rounded text-text border border-border"
              title="查看所有文件的完整 diff"
            >
              全部
            </button>
            <button
              onClick={loadFiles}
              disabled={loading}
              className="px-2 py-0.5 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
            >
              {t('diff.git.refresh')}
            </button>
          </div>
        </div>
        {files.length === 0 ? (
          <div className="p-3 text-xs text-text-tertiary text-center">
            {loading ? '加载中...' : t('diff.git.no_changes')}
          </div>
        ) : (
          <ul className="py-1">
            {files.map((f) => (
              <li
                key={f.path}
                onClick={() => setSelectedFile(f.path)}
                onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); setSelectedFile(f.path); } }}
                tabIndex={0}
                role="button"
                className={`px-3 py-1.5 cursor-pointer text-xs flex items-center gap-2 ${
                  selectedFile === f.path
                    ? 'bg-accent/20'
                    : 'hover:bg-surface-hover'
                }`}
              >
                <span className="text-xs font-mono w-6 shrink-0 text-text-tertiary">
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
        {showAllDiff && patch && (
          <div className="px-3 py-1 border-b border-border bg-accent/10 text-xs text-accent">
            全部变更 diff（{files.length} 个文件）
          </div>
        )}
        {patch ? (
          <DiffPatchView patch={patch} />
        ) : (
          <div className="p-4 text-xs text-text-tertiary">
            {loading ? '加载中...' : '← 选择一个文件查看 diff，或点击"全部"查看完整变更'}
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
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => { isMountedRef.current = false; };
  }, []);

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
      if (!isMountedRef.current) return;
      setPatch(result);
    } catch (e) {
      if (!isMountedRef.current) return;
      toast('error', `对比失败: ${e}`);
    } finally {
      if (isMountedRef.current) setLoading(false);
    }
  }, [fileA, fileB, t]);

  return (
    <div className="flex flex-1 flex-col overflow-hidden">
      {/* 输入区 */}
      <div className="flex items-center gap-2 px-3 py-2 border-b border-border bg-surface-hover">
        <input
          type="text"
          value={fileA}
          onChange={(e) => setFileA(e.target.value)}
          placeholder={t('diff.compare.file_a')}
          className="flex-1 px-2 py-1 text-xs bg-surface text-text border border-border rounded outline-none focus:border-accent"
        />
        <span className="text-text-tertiary text-xs">vs</span>
        <input
          type="text"
          value={fileB}
          onChange={(e) => setFileB(e.target.value)}
          placeholder={t('diff.compare.file_b')}
          className="flex-1 px-2 py-1 text-xs bg-surface text-text border border-border rounded outline-none focus:border-accent"
        />
        <button
          onClick={handleCompare}
          disabled={loading}
          className="px-3 py-1 text-xs bg-accent hover:bg-accent-hover disabled:opacity-50 rounded text-white"
        >
          {loading ? '⏳' : t('diff.compare.button')}
        </button>
      </div>

      {/* patch 内容 */}
      <div className="flex-1 overflow-auto">
        {patch ? (
          <DiffPatchView patch={patch} />
        ) : (
          <div className="p-4 text-xs text-text-tertiary">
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

export const DiffPatchView = React.memo(function DiffPatchView({ patch }: { patch: string }) {
  if (!patch) {
    return <div className="p-4 text-xs text-text-tertiary">（无 diff 内容）</div>;
  }

  const lines = patch.split('\n');

  return (
    <pre className="text-xs font-mono leading-relaxed">
      {lines.map((line, idx) => {
        let className = 'text-text px-3 ';
        if (line.startsWith('+++') || line.startsWith('---')) {
          className += 'bg-accent/15 text-accent';
        } else if (line.startsWith('@@')) {
          className += 'bg-info/15 text-info';
        } else if (line.startsWith('+')) {
          className += 'bg-success/15 text-success';
        } else if (line.startsWith('-')) {
          className += 'bg-error/15 text-error';
        } else if (line.startsWith('diff ')) {
          className += 'bg-warning/15 text-warning font-bold';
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
