/**
 * 借鉴 OpenIDEA `ide-text` 的版本/换行边界契约，在 SinoCode 现有 Monaco model + 字符串 tab
 * 之上做轻量同步：不引入 rope、不改写 Monaco 为唯一真源，只提供外部改写回读时的冲突判定。
 */

export interface TextVersionSnapshot {
  content: string;
  version: number;
}

export interface ExternalSyncDecision<T extends TextVersionSnapshot> {
  tab: T;
  diskContent: string;
  changedSinceBaseline: boolean;
  diskChanged: boolean;
  safeApply: boolean;
}

const EOL_PATTERN = /\r\n|\r/g;

/** 归一化换行用于比较；行尾差异不应制造“外部改写”假阳性。 */
export function normalizeLineEndings(text: string): string {
  return text.replace(EOL_PATTERN, "\n");
}

/** 轻量版本指纹：FNV-1a 32-bit，只用于冲突判定，不做内容寻址或安全校验。 */
export function contentVersion(text: string): number {
  let hash = 0x811c9dc5;
  const normalized = normalizeLineEndings(text);
  for (let index = 0; index < normalized.length; index += 1) {
    hash ^= normalized.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

export function versionFromSnapshot(snapshot: TextVersionSnapshot): number {
  return snapshot.version || contentVersion(snapshot.content);
}

/**
 * 外部改写回读决策：磁盘内容变化且本地相对 baseline 也有未保存编辑时，禁止静默覆盖 tab。
 * 仅换行风格变化时视为未变化，保留本地编辑体验。
 */
export function decideExternalSync<T extends TextVersionSnapshot>(
  tab: T,
  diskContent: string,
  baselineVersion: number,
): ExternalSyncDecision<T> {
  const currentVersion = versionFromSnapshot(tab);
  const changedSinceBaseline = currentVersion !== baselineVersion;
  const diskChanged = contentVersion(diskContent) !== baselineVersion;
  return {
    tab,
    diskContent,
    changedSinceBaseline,
    diskChanged,
    safeApply: !(changedSinceBaseline && diskChanged),
  };
}

/** UTF-16 偏移对应的 1-based Monaco 行/列；越界位置钉在文末。 */
export function positionFromUtf16Offset(text: string, offset: number): { line: number; column: number } {
  const clamped = Math.max(0, Math.min(offset, text.length));
  let line = 1;
  let lineStart = 0;
  for (let index = 0; index < clamped; index += 1) {
    if (text.charCodeAt(index) === 10) {
      line += 1;
      lineStart = index + 1;
    }
  }
  return { line, column: clamped - lineStart + 1 };
}
