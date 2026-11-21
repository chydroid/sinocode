// Diff 统计工具（从 Editor.tsx 抽取的纯函数，便于单元测试）
//
// v1.0.468 修复：原实现用「多重集合差集」（Map 计数）近似统计增删行，对**行尾符**
// 敏感：源文件是 CRLF、编辑器落盘成 LF 时，每行末尾多出的 `\r` 让集合里每一条
// 都判为「不同」，7000+ 行的 CHANGELOG 局部改动 50 行也会报成 +7000/-7000。
// 改为真正的 LCS（最长公共子序列）行级 diff：先归一化行尾符，再用 DP 求 LCS 长度，
// 新增 = |modified| - |LCS|、删除 = |original| - |LCS|，语义与 git 行级 diff 一致。

export interface DiffStats {
  additions: number;
  deletions: number;
}

/** 计算 diff 统计：新增行数和删除行数（LCS 行级 diff，O(n*m) 时间 / O(min(n,m)) 空间） */
export function computeDiffStats(original: string, modified: string): DiffStats {
  if (!original && !modified) return { additions: 0, deletions: 0 };
  if (!original) return { additions: modified.split("\n").length, deletions: 0 };
  if (!modified) return { additions: 0, deletions: original.split("\n").length };

  // 归一化行尾符：CRLF / 孤立 CR 一律转 LF，避免行身份因换行符不同而误判
  const norm = (s: string) => s.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const origLines = norm(original).split("\n");
  const modLines = norm(modified).split("\n");

  // 超大文件（>4000 行）回退到归一化后的集合差集，避免 O(n*m) DP 阻塞 UI；
  // 归一化已消除行尾符差异，集合差集在常规编辑场景下与 LCS 结果一致。
  if (origLines.length > 4000 || modLines.length > 4000) {
    const origSet = new Map<string, number>();
    for (const line of origLines) {
      origSet.set(line, (origSet.get(line) || 0) + 1);
    }
    const modSet = new Map<string, number>();
    for (const line of modLines) {
      modSet.set(line, (modSet.get(line) || 0) + 1);
    }
    let additions = 0;
    let deletions = 0;
    for (const [line, count] of modSet) {
      const origCount = origSet.get(line) || 0;
      if (count > origCount) additions += count - origCount;
    }
    for (const [line, count] of origSet) {
      const modCount = modSet.get(line) || 0;
      if (count > modCount) deletions += count - modCount;
    }
    return { additions, deletions };
  }

  const lcs = longestCommonSubsequenceLength(origLines, modLines);
  return {
    additions: modLines.length - lcs,
    deletions: origLines.length - lcs,
  };
}

/**
 * 求两个字符串数组的最长公共子序列长度（LCS）
 * 使用滚动数组 DP，O(n*m) 时间、O(min(n,m)) 空间
 */
export function longestCommonSubsequenceLength(a: string[], b: string[]): number {
  // 让 a 为较长者，保证内层 DP 数组长度为 min(n,m)+1
  if (a.length < b.length) return longestCommonSubsequenceLength(b, a);

  let prev = new Array<number>(b.length + 1).fill(0);
  for (let i = 1; i <= a.length; i++) {
    const curr = new Array<number>(b.length + 1).fill(0);
    const aLine = a[i - 1];
    for (let j = 1; j <= b.length; j++) {
      if (aLine === b[j - 1]) {
        curr[j] = prev[j - 1] + 1;
      } else {
        curr[j] = prev[j] > curr[j - 1] ? prev[j] : curr[j - 1];
      }
    }
    prev = curr;
  }
  return prev[b.length];
}
