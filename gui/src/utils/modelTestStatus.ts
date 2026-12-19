/**
 * 模型连接测试失败记录（持久有效）。
 *
 * 需求：编辑提供商页「测试连接」判定模型不可用后，模型列表里该模型名前显示
 * 灰色 X；悬停 200ms 显示最近一次测试结果。结果持久保留，直到该模型再次
 * 测试成功（清除标记）或从模型列表中被移除。
 *
 * 实现：记录存 localStorage；应用每次挂载时载入。
 */

export interface ModelTestFailure {
  /** 最近一次测试失败的错误信息（悬停提示内容） */
  message: string;
  /** 测试时间（Unix 毫秒） */
  at: number;
}

export type ModelTestFailureMap = Record<string, ModelTestFailure>;

const STORAGE_KEY = "sinocode.modelTestFailures.v1";

/** 失败记录的键：提供商名 + 模型名（同一模型在不同提供商下互不影响）。 */
export function modelTestKey(provider: string, model: string): string {
  return `${provider}::${model}`;
}

function readStored(): ModelTestFailureMap {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return {};
    return parsed as ModelTestFailureMap;
  } catch {
    return {};
  }
}

function writeStored(failures: ModelTestFailureMap): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(failures));
  } catch {
    // localStorage 不可用（隐私模式/配额满）时静默降级为「本次应用运行内有效」
  }
}

/** 读取持久化的测试失败记录。 */
export function loadModelTestFailures(): ModelTestFailureMap {
  return readStored();
}

/** 记录一次测试失败（覆盖该模型上一次结果）。 */
export function recordModelTestFailure(
  provider: string,
  model: string,
  message: string,
): ModelTestFailureMap {
  const failures = { ...readStored() };
  failures[modelTestKey(provider, model)] = { message, at: Date.now() };
  writeStored(failures);
  return failures;
}

/** 测试成功后清除该模型的失败标记。 */
export function clearModelTestFailure(provider: string, model: string): ModelTestFailureMap {
  const failures = { ...readStored() };
  delete failures[modelTestKey(provider, model)];
  writeStored(failures);
  return failures;
}
