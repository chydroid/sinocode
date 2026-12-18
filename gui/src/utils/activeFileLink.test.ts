import { describe, expect, it } from "vitest";
import {
  ancestorChainOfPath,
  normalizePathForCompare,
  relativePathUnderRoot,
  resolvePathForLink,
} from "./activeFileLink";

describe("activeFileLink 路径工具", () => {
  it("Windows verbatim 前缀在折叠斜杠前被剥离，与普通路径归一化一致", () => {
    expect(normalizePathForCompare("\\\\?\\D:\\proj\\src\\Run.rs")).toBe(
      "d:/proj/src/run.rs"
    );
    expect(normalizePathForCompare("D:/proj/src/Run.rs")).toBe("d:/proj/src/run.rs");
    // UNC verbatim 前缀恢复成 //server/share，且保留大小写不敏感
    expect(normalizePathForCompare("\\\\?\\UNC\\Server\\Share\\a.rs")).toBe(
      "//server/share/a.rs"
    );
    expect(normalizePathForCompare("//Server/Share/a.rs")).toBe("//server/share/a.rs");
    // Linux 路径保留大小写敏感性
    expect(normalizePathForCompare("/Home/User/A.rs")).toBe("/Home/User/A.rs");
  });

  it("resolvePathForLink 解析 verbatim / 相对 / UNC / Unix 路径", () => {
    expect(resolvePathForLink("\\\\?\\D:\\proj\\src\\a.rs", "D:/proj")).toBe(
      "D:/proj/src/a.rs"
    );
    expect(resolvePathForLink("src\\a.rs", "\\\\?\\D:\\proj")).toBe("D:/proj/src/a.rs");
    expect(resolvePathForLink("src/../lib/a.rs", "D:/proj")).toBe("D:/proj/lib/a.rs");
    expect(resolvePathForLink("\\\\?\\UNC\\Server\\Share\\dir\\a.rs")).toBe(
      "//Server/Share/dir/a.rs"
    );
    expect(resolvePathForLink("/home/user/a.rs")).toBe("/home/user/a.rs");
  });

  it("relativePathUnderRoot 兼容 verbatim 条目路径与普通根路径", () => {
    expect(
      relativePathUnderRoot("\\\\?\\D:\\proj\\src\\a.rs", "D:/proj")
    ).toEqual(["src", "a.rs"]);
    expect(
      relativePathUnderRoot("D:/proj/src/a.rs", "\\\\?\\D:\\proj")
    ).toEqual(["src", "a.rs"]);
    expect(relativePathUnderRoot("\\\\?\\E:\\other\\a.rs", "D:/proj")).toBeNull();
  });

  it("ancestorChainOfPath 保留 verbatim / 盘符 / Unix 前缀原样", () => {
    expect(
      ancestorChainOfPath("\\\\?\\D:\\proj\\src\\components\\chat", 3)
    ).toEqual([
      "\\\\?\\D:\\proj\\src",
      "\\\\?\\D:\\proj\\src\\components",
      "\\\\?\\D:\\proj\\src\\components\\chat",
    ]);
    expect(ancestorChainOfPath("D:\\proj\\src\\components", 2)).toEqual([
      "D:\\proj\\src",
      "D:\\proj\\src\\components",
    ]);
    expect(ancestorChainOfPath("/home/user/proj/src/a", 2)).toEqual([
      "/home/user/proj/src",
      "/home/user/proj/src/a",
    ]);
    expect(ancestorChainOfPath("D:\\proj\\src", 5)).toEqual([]);
  });
});
