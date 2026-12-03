export interface DisambiguatedTab {
  path: string;
  name: string;
  tabType?: "file" | "tool" | "image";
}

export function normalizeTabPath(path: string): string[] {
  return path.replace(/\\/g, "/").split("/").filter(Boolean);
}

function baseName(path: string): string {
  const segments = normalizeTabPath(path);
  return segments[segments.length - 1] ?? path;
}

function parentNames(path: string): string[] {
  return normalizeTabPath(path).slice(0, -1).reverse();
}

export function disambiguateTabTitles<T extends DisambiguatedTab>(tabs: readonly T[]): Map<string, string> {
  const groups = new Map<string, T[]>();
  for (const tab of tabs) {
    if (tab.tabType === "tool") continue;
    const name = tab.name || baseName(tab.path);
    const group = groups.get(name);
    if (group) group.push(tab);
    else groups.set(name, [tab]);
  }

  const out = new Map<string, string>();
  for (const group of groups.values()) {
    if (group.length < 2) continue;
    const parentLists = group.map((tab) => parentNames(tab.path));
    const nameCounts = new Map<string, number>();
    for (const parents of parentLists) {
      for (const name of new Set(parents)) nameCounts.set(name, (nameCounts.get(name) ?? 0) + 1);
    }

    const suffixCounts = new Map<string, number>();
    const suffixLists = parentLists.map((parents) => {
      let suffix = "";
      return parents.map((name) => {
        suffix = suffix ? `${name}/${suffix}` : name;
        suffixCounts.set(suffix, (suffixCounts.get(suffix) ?? 0) + 1);
        return suffix;
      });
    });

    group.forEach((tab, index) => {
      const parents = parentLists[index] ?? [];
      const uniqueParent = parents.find((name) => nameCounts.get(name) === 1);
      const suffixes = suffixLists[index] ?? [];
      const uniqueSuffix = suffixes.find((suffix, depth) => depth > 0 && suffixCounts.get(suffix) === 1);
      out.set(tab.path, uniqueParent ?? uniqueSuffix ?? suffixes[suffixes.length - 1] ?? "/");
    });
  }
  return out;
}

export function tabTitleFor<T extends DisambiguatedTab>(
  tab: T,
  disambiguated: ReadonlyMap<string, string>,
): string {
  if (tab.tabType === "tool") return tab.name;
  const hint = disambiguated.get(tab.path);
  return hint ? `${tab.name || baseName(tab.path)} — ${hint}` : tab.name || baseName(tab.path);
}
