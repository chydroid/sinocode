import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { mockInvoke } from "../test/setup";
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import {
  UPDATE_CHECK_INTERVAL_MS,
  startPeriodicUpdateCheck,
  stopPeriodicUpdateCheck,
  getDownloadState,
  getLastCheckResult,
  checkUpdate,
  isAutoUpdateEnabled,
  setAutoUpdateEnabled,
} from "./update";

/** 构造一个「发现新版本但无 GUI 安装包」的后端返回：只检测、不触发下载 */
function newVersionResult(version: string) {
  return {
    current_version: "1.0.0",
    latest_version: version,
    update_available: true,
    release_url: "",
    body: "",
    exe_url: "",
    cli_zip_url: "",
    exe_size: 0,
    cli_zip_size: 0,
  };
}

function latestResult() {
  return {
    current_version: "1.0.605",
    latest_version: "1.0.605",
    update_available: false,
    release_url: "",
    body: "",
    exe_url: "",
    cli_zip_url: "",
    exe_size: 0,
    cli_zip_size: 0,
  };
}

/** 从 setup 的 invoke mock 上读调用次数（mockInvoke 只换实现，不清调用记录） */
const invokeMock = () => tauriInvoke as unknown as ReturnType<typeof vi.fn>;
const updateCheckCalls = () =>
  (invokeMock().mock.calls as unknown[][]).filter((c) => c[0] === "update_check").length;

describe("周期更新检测", () => {
  let stop: (() => void) | null = null;

  beforeEach(() => {
    vi.useFakeTimers();
    invokeMock().mockClear();
    setAutoUpdateEnabled(true);
    mockInvoke((cmd) =>
      cmd === "update_check" ? Promise.resolve(newVersionResult("9.9.9")) : Promise.resolve(undefined),
    );
  });

  afterEach(() => {
    stop?.();
    stop = null;
    stopPeriodicUpdateCheck();
    vi.useRealTimers();
    vi.restoreAllMocks();
    invokeMock().mockClear();
  });

  it("间隔是 25 分钟，与 TUI/REPL 的 UPDATE_CHECK_INTERVAL_SECS 同口径", () => {
    // CLI 侧对应 UPDATE_CHECK_INTERVAL_SECS = 25*60 秒；两侧不一致会让
    // 用户在不同入口感知新版本的时效出现偏差，这类偏差没人会主动发现。
    expect(UPDATE_CHECK_INTERVAL_MS).toBe(25 * 60 * 1000);
  });

  it("启动后不立即检查，到点才查一次", async () => {
    stop = startPeriodicUpdateCheck();
    expect(updateCheckCalls()).toBe(0);

    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    expect(updateCheckCalls()).toBe(1);
  });

  it("连续跑多个周期，每周期各查一次", async () => {
    stop = startPeriodicUpdateCheck();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS * 3);
    expect(updateCheckCalls()).toBe(3);
  });

  it("检测到新版本会写进全局状态，供标题栏/设置页读取", async () => {
    stop = startPeriodicUpdateCheck();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);

    expect(getDownloadState().updateAvailable).toBe(true);
    expect(getDownloadState().latestVersion).toBe("9.9.9");
    expect(getLastCheckResult()?.latest_version).toBe("9.9.9");
  });

  it("新版本没有 GUI 安装包时不下载，只保留「可用」状态", async () => {
    stop = startPeriodicUpdateCheck();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    // exe_url 为空 → 不应发起 update_download
    const invokes = invokeMock().mock.calls as unknown[][];
    expect(invokes.some((c) => c[0] === "update_download")).toBe(false);
    expect(getDownloadState().phase).not.toBe("downloading");
  });

  it("已是最新版本时不留下「可用」标记", async () => {
    mockInvoke((cmd) =>
      cmd === "update_check" ? Promise.resolve(latestResult()) : Promise.resolve(undefined),
    );
    stop = startPeriodicUpdateCheck();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    expect(getDownloadState().updateAvailable).toBe(false);
  });

  it("停掉之后不再发请求", async () => {
    stop = startPeriodicUpdateCheck();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    expect(updateCheckCalls()).toBe(1);

    stop();
    stop = null;
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS * 5);
    expect(updateCheckCalls()).toBe(1);
  });

  it("重复启动是幂等的，不会出现两个循环并行发请求", async () => {
    const first = startPeriodicUpdateCheck();
    // 旧实现只保留一个 _periodicStop，第二个 start 会把第一个「遗忘」在
    // 后台继续跑；这里断言停掉第一个后确实不再有请求。
    startPeriodicUpdateCheck();
    stop = stopPeriodicUpdateCheck;
    first();
    stopPeriodicUpdateCheck();

    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS * 3);
    expect(updateCheckCalls()).toBe(0);
  });

  it("检查失败静默，不抛出也不打断后续周期", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    mockInvoke((cmd) =>
      cmd === "update_check"
        ? Promise.reject(new Error("network down"))
        : Promise.resolve(undefined),
    );
    stop = startPeriodicUpdateCheck();

    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    expect(warn).toHaveBeenCalled();
    // 下一轮仍然会发请求（网络恢复后能自愈）
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    expect(updateCheckCalls()).toBe(2);
  });

  it("自动更新关闭时完全不做后台检测（开关语义不能被悄悄绕过）", async () => {
    setAutoUpdateEnabled(false);
    stop = startPeriodicUpdateCheck();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS * 2);
    expect(updateCheckCalls()).toBe(0);
    // 开关本身没被改动
    expect(isAutoUpdateEnabled()).toBe(false);
  });

  it("下载进行中时周期检查不打断 downloading 状态", async () => {
    // 用独立模块实例：本用例会让状态永久停在 downloading（下载永不完成），
    // 共用模块会污染后续用例的 phase 判断。
    vi.resetModules();
    const mod = await import("./update");
    mockInvoke((cmd) =>
      cmd === "update_check"
        ? Promise.resolve(newVersionResult("9.9.9"))
        : cmd === "update_download"
        ? new Promise(() => {})
        : Promise.resolve(undefined),
    );

    void mod.downloadUpdate("https://example.com/x.zip", 100, "9.9.9");
    await vi.advanceTimersByTimeAsync(0);
    expect(mod.getDownloadState().phase).toBe("downloading");

    const stopInner = mod.startPeriodicUpdateCheck();
    const callsBefore = updateCheckCalls();
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    // 周期检查不应把 downloading 打回 checking（进度条会消失）
    expect(updateCheckCalls()).toBe(callsBefore);
    expect(mod.getDownloadState().phase).toBe("downloading");
    stopInner();
  });

  it("切回前台时立刻检查一次，而不是干等下一个周期", async () => {
    stop = startPeriodicUpdateCheck();
    // 先跑满一个周期，保证定时器已排上
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
    const before = updateCheckCalls();

    // jsdom 默认 visibilityState 是 prerender（非 visible），需要显式切成 visible。
    // 用完必须还原：这是对 document 的全局改写，留着会让后续用例的可见性状态错乱。
    const descriptor = Object.getOwnPropertyDescriptor(Document.prototype, "visibilityState");
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
    try {
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(0);
      expect(updateCheckCalls()).toBe(before + 1);
    } finally {
      if (descriptor) {
        Object.defineProperty(document, "visibilityState", descriptor);
      } else {
        delete (document as any).visibilityState;
      }
    }
  });

  it("下载中重复调用 downloadUpdate 共享同一个 Promise，都拿到真实路径", async () => {
    // 用独立实例，避免把本模块的 phase 永久停在 downloading
    vi.resetModules();
    // 前面测试的 afterEach 里 vi.restoreAllMocks() 会清掉 setup 中 listen 的
    // mockResolvedValue 实现；downloadUpdate 完成路径的 finally 会调用 unlisten，
    // 这里为新模块实例恢复 listen mock，否则 onProgress 是 undefined。
    const eventMod = await import("@tauri-apps/api/event");
    vi.mocked(eventMod.listen).mockResolvedValue(() => Promise.resolve());
    const mod = await import("./update");
    let resolveDownload: (path: string) => void = () => {};
    mockInvoke((cmd) =>
      cmd === "update_download"
        ? new Promise<string>((r) => {
            resolveDownload = r;
          })
        : Promise.resolve(undefined),
    );

    const first = mod.downloadUpdate("https://example.com/a.zip", 100, "9.9.9");
    await vi.advanceTimersByTimeAsync(0);
    expect(mod.getDownloadState().phase).toBe("downloading");

    // 第二次调用复用同一个进行中的 Promise，不重置进度、不重复发起下载
    const second = mod.downloadUpdate("https://example.com/a.zip", 100, "9.9.9");
    await vi.advanceTimersByTimeAsync(0);
    expect(invokeMock().mock.calls.filter((c) => c[0] === "update_download").length).toBe(1);

    // 下载完成后两个调用方都拿到真实路径。旧实现第二次调用直接返回空串
    // （`_downloadState.exePath` 此刻仍为 ""），调用方据此误报「下载完成」。
    resolveDownload("C:/tmp/setup.exe");
    await vi.advanceTimersByTimeAsync(0);
    expect(await first).toBe("C:/tmp/setup.exe");
    expect(await second).toBe("C:/tmp/setup.exe");
    expect(mod.getDownloadState().phase).toBe("ready");
  });

  it("周期检查与手动检查撞车时只发一次请求（请求级去重）", async () => {
    let resolve: (v: unknown) => void = () => {};
    mockInvoke(
      (cmd) =>
        new Promise((r) => {
          if (cmd === "update_check") resolve = r as (v: unknown) => void;
          else r(undefined);
        }),
    );

    const a = checkUpdate("1.0.0");
    const b = checkUpdate("1.0.0");
    expect(updateCheckCalls()).toBe(1);

    resolve(newVersionResult("9.9.9"));
    await Promise.all([a, b]);
    expect(updateCheckCalls()).toBe(1);
  });
});

describe("已下载安装包失效处理", () => {
  beforeEach(() => {
    localStorage.clear();
    invokeMock().mockClear();
  });

  afterEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
    invokeMock().mockClear();
  });

  it("持久化的已就绪安装包被清理后，检查更新会清掉就绪状态回到可下载", async () => {
    vi.resetModules();
    const mod = await import("./update");
    mod.saveReadyDownload({
      version: "9.9.9",
      exePath: "/missing/setup.exe",
      exeSize: 100,
    });
    mockInvoke((cmd) =>
      cmd === "update_check"
        ? Promise.resolve({
            ...newVersionResult("9.9.9"),
            exe_url: "https://example.com/setup.exe",
            exe_size: 100,
          })
        : cmd === "update_verify_download"
          ? Promise.resolve(false)
          : Promise.resolve(undefined),
    );

    const res = await mod.checkUpdate("1.0.0");
    expect(res.latest_version).toBe("9.9.9");
    expect(mod.getDownloadState().phase).toBe("idle");
    expect(mod.getDownloadState().exePath).toBe("");
    expect(mod.getDownloadState().updateAvailable).toBe(true);
    expect(mod.getReadyDownload()).toBeNull();
  });

  it("安装包失效时 installUpdate 不发 update_install，并清掉就绪状态", async () => {
    vi.resetModules();
    const mod = await import("./update");
    mod.saveReadyDownload({
      version: "9.9.9",
      exePath: "/missing/setup.exe",
      exeSize: 100,
    });
    mockInvoke((cmd) =>
      cmd === "update_verify_download"
        ? Promise.resolve(false)
        : Promise.resolve(undefined),
    );

    await expect(
      mod.installUpdate("9.9.9", "/missing/setup.exe", 100),
    ).rejects.toThrow(/重新下载/);
    const calls = invokeMock().mock.calls as unknown[][];
    expect(calls.some((c) => c[0] === "update_install")).toBe(false);
    expect(mod.getReadyDownload()).toBeNull();
    expect(mod.getDownloadState().phase).toBe("idle");
  });
});
