import { invoke } from "@tauri-apps/api/core";

// =============================================================================
// 系统通知服务
// =============================================================================
// 提供系统通知（右下角弹出 + 声音提醒）能力
// 支持任务完成通知和用户提问通知
//
// 架构：
// - 系统通知：使用 tauri-plugin-notification 插件的内置命令
//   (notification:notify / notification:is_permission_granted / notification:request_permission)
// - 声音提醒：使用自定义 play_system_sound 后端命令
// - 降级方案：系统通知不可用时，通过 DOM CustomEvent 触发应用内弹窗
// =============================================================================

export type NotificationType = "task_complete" | "question" | "info";

export interface NotificationOptions {
  /** 通知标题 */
  title: string;
  /** 通知正文 */
  body: string;
  /** 通知类型（决定声音） */
  type?: NotificationType;
  /** 是否需要声音提醒（默认 true） */
  sound?: boolean;
  /** 是否需要弹窗提醒（默认 true） */
  showPopup?: boolean;
}

/**
 * 通知权限状态
 */
export interface NotificationPermission {
  granted: boolean;
  /** 首次使用标记：权限是否已经请求过 */
  requested: boolean;
}

// 本地存储键名
const PERMISSION_STORAGE_KEY = "cncoder.notification.permission";
const PREFS_STORAGE_KEY = "cncoder.notification.prefs";

/**
 * 通知偏好设置
 */
export interface NotificationPrefs {
  /** 是否启用任务完成通知 */
  enabledOnTaskComplete: boolean;
  /** 是否启用用户提问通知 */
  enabledOnQuestion: boolean;
  /** 是否启用声音提醒 */
  soundEnabled: boolean;
}

const DEFAULT_PREFS: NotificationPrefs = {
  enabledOnTaskComplete: true,
  enabledOnQuestion: true,
  soundEnabled: true,
};

/**
 * 获取通知偏好设置
 */
export function getNotificationPrefs(): NotificationPrefs {
  try {
    const stored = localStorage.getItem(PREFS_STORAGE_KEY);
    if (stored) {
      return { ...DEFAULT_PREFS, ...JSON.parse(stored) };
    }
  } catch {}
  return { ...DEFAULT_PREFS };
}

/**
 * 保存通知偏好设置
 */
export function saveNotificationPrefs(prefs: Partial<NotificationPrefs>): void {
  try {
    const current = getNotificationPrefs();
    localStorage.setItem(PREFS_STORAGE_KEY, JSON.stringify({ ...current, ...prefs }));
  } catch {}
}

/**
 * 检查通知权限状态
 */
export async function checkNotificationPermission(): Promise<NotificationPermission> {
  try {
    // 使用 notification 插件的内置命令
    const result = await invoke<{ data: { permission: string } } | string>(
      "plugin:notification|is_permission_granted"
    );
    // 兼容不同返回格式
    let granted = false;
    if (typeof result === "string") {
      granted = result === "granted" || result === "true";
    } else if (result && typeof result === "object" && "data" in result) {
      granted = (result as any).data?.permission === "granted";
    }

    let requested = false;
    try {
      const stored = localStorage.getItem(PERMISSION_STORAGE_KEY);
      if (stored) requested = JSON.parse(stored).requested === true;
    } catch {}
    return { granted, requested };
  } catch {
    return { granted: false, requested: false };
  }
}

/**
 * 请求通知权限
 */
export async function requestNotificationPermission(): Promise<boolean> {
  try {
    const result = await invoke<{ data: { permission: string } } | string>(
      "plugin:notification|request_permission"
    );
    let granted = false;
    if (typeof result === "string") {
      granted = result === "granted" || result === "true";
    } else if (result && typeof result === "object" && "data" in result) {
      granted = (result as any).data?.permission === "granted";
    }
    localStorage.setItem(
      PERMISSION_STORAGE_KEY,
      JSON.stringify({ granted, requested: true, timestamp: Date.now() })
    );
    return granted;
  } catch {
    return false;
  }
}

/**
 * 播放系统声音
 */
async function playSound(soundType: string): Promise<void> {
  try {
    await invoke("play_system_sound", { sound_type: soundType });
  } catch (err) {
    console.warn("播放系统声音失败:", err);
  }
}

/**
 * 发送系统通知
 *
 * 优先使用系统级通知（右下角弹出）+ 声音提醒
 * 如果系统通知不可用，降级为应用内 Toast 提醒
 *
 * 每次发送前主动向系统请求/确认通知权限，确保 Windows 上应用
 * 在首次使用时被标记为允许发送通知。
 */
export async function sendNotification(options: NotificationOptions): Promise<void> {
  const {
    title,
    body,
    type = "info",
    sound = true,
    showPopup = true,
  } = options;

  // 0. 先确保通知权限已被系统授予（首次会触发系统权限申请）
  try {
    await ensureNotificationPermission();
  } catch {
    // 权限请求失败不阻塞通知，继续尝试发送
  }

  // 1. 播放声音（独立于系统通知）
  if (sound) {
    const soundType = type === "task_complete" ? "task_complete" : type === "question" ? "question" : "beep";
    playSound(soundType).catch(() => {});
  }

  // 2. 发送系统通知弹窗
  if (showPopup) {
    try {
      await invoke("plugin:notification|notify", {
        title,
        body,
      });
    } catch (err) {
      // 系统通知不可用，降级为应用内弹窗
      console.warn("系统通知发送失败，降级为应用内提醒:", err);
      window.dispatchEvent(
        new CustomEvent("cncoder:notification", {
          detail: { title, body, type, sound },
        })
      );
    }
  }
}

/**
 * 发送任务完成通知
 */
export async function notifyTaskComplete(details?: string): Promise<void> {
  const prefs = getNotificationPrefs();
  if (!prefs.enabledOnTaskComplete) return;

  const body = details || "任务已完成，请查看结果。";
  await sendNotification({
    title: "✅ 任务完成",
    body,
    type: "task_complete",
    sound: prefs.soundEnabled,
  });
}

/**
 * 发送用户提问通知
 */
export async function notifyQuestion(details?: string): Promise<void> {
  const prefs = getNotificationPrefs();
  if (!prefs.enabledOnQuestion) return;

  const body = details || "需要您回答问题，请切换到 CnCoder 窗口。";
  await sendNotification({
    title: "❓ 需要您回答",
    body,
    type: "question",
    sound: prefs.soundEnabled,
  });
}

/**
 * 首次使用权限引导
 *
 * 在应用启动时调用，检查是否为首次使用通知功能：
 * - 首次使用：请求权限
 * - 已授权：直接返回
 * - 已拒绝：静默（用户可在设置中重新开启）
 */
export async function ensureNotificationPermission(): Promise<boolean> {
  const { granted, requested } = await checkNotificationPermission();

  if (granted) return true;

  if (!requested) {
    return await requestNotificationPermission();
  }

  return false;
}
