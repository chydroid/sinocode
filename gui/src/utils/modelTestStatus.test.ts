import { beforeEach, describe, expect, it } from "vitest";
import {
  clearModelTestFailure,
  loadModelTestFailures,
  modelTestKey,
  recordModelTestFailure,
} from "./modelTestStatus";

describe("modelTestStatus", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("失败记录持久保留（跨应用重启不丢失）", () => {
    recordModelTestFailure("p", "m", "超时");
    // 模拟应用重启：重新载入（持久记录仍在）
    const loaded = loadModelTestFailures();
    expect(loaded[modelTestKey("p", "m")]?.message).toBe("超时");
  });

  it("测试成功后清除该模型标记，不影响其它模型", () => {
    recordModelTestFailure("p", "m1", "失败1");
    recordModelTestFailure("p", "m2", "失败2");
    const after = clearModelTestFailure("p", "m1");
    expect(after[modelTestKey("p", "m1")]).toBeUndefined();
    expect(after[modelTestKey("p", "m2")]?.message).toBe("失败2");
  });

  it("不同提供商的同名模型互不影响", () => {
    recordModelTestFailure("p1", "m", "失败");
    expect(loadModelTestFailures()[modelTestKey("p2", "m")]).toBeUndefined();
  });

  it("损坏的存储数据降级为空记录", () => {
    localStorage.setItem("sinocode.modelTestFailures.v1", "{不是JSON");
    expect(loadModelTestFailures()).toEqual({});
  });
});
