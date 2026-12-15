import { invoke } from "@tauri-apps/api/core";

import type { SimulationTrack } from "./track-map";

export interface AccountItem {
  name: string;
  userid: string;
}

export interface RunConfig {
  minutes: number;
  seconds: number;
  distanceKm: number;
  count: number;
  quickMode: boolean;
  lastSelectedAccount: string;
}

export interface WechatWindowStatus {
  supported?: boolean;
  online: boolean;
  pid: number;
  message: string;
}

export interface MacosCaptureStatus {
  cert_installed: boolean;
  capturing: boolean;
  message: string;
}

export interface RouteCheckpoint {
  name: string;
  lat: number;
  lng: number;
}

export interface StartRunResult {
  success: boolean;
  record_id: string;
  retried_random_route: boolean;
  error_message: string;
  checkpoints?: RouteCheckpoint[];
}

export const isTauri = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

export const isMacOS = (): boolean => {
  if (typeof navigator === "undefined") return false;
  return /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent);
};

/**
 * 在浏览器里用 `npm run dev` 预览界面时没有 Rust 后端，
 * 这里给一套假数据，方便调 UI。正式打包后永远走 Tauri。
 */
const mockEnabled = (): boolean => !isTauri() && Boolean((import.meta as any).env?.DEV);

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

const mock: Record<string, (args: any) => Promise<any>> = {
  async load_app_state() {
    const accounts = JSON.parse(localStorage.getItem("shnu_accounts") || "[]");
    const config = JSON.parse(localStorage.getItem("shnu_config") || "null");
    return { accounts, config: config ?? undefined };
  },
  async save_app_state() {},
  async check_network() {
    await wait(200);
    return { online: navigator.onLine, latency_ms: 42 };
  },
  async check_wechat_window() {
    await wait(300);
    if (isMacOS()) {
      return {
        supported: false,
        online: false,
        pid: 0,
        message: "macOS 因系统内存保护机制暂不支持自动读取微信进程，请直接手动输入账号 ID",
      };
    }
    return { supported: true, online: true, pid: 4242, message: "" };
  },
  async scan_wechat_user_id() {
    await wait(1200);
    return "a1b2c3d4e5f60718293a4b5c6d7e8f90";
  },
  async check_macos_capture_status() {
    await wait(200);
    return {
      cert_installed: true,
      capturing: false,
      message: "本地监听证书已就绪，可以一键获取账号 ID",
    };
  },
  async install_macos_capture_cert() {
    await wait(400);
    return "本地证书已安装并信任";
  },
  async start_macos_wechat_capture() {
    await wait(1200);
    return "a1b2c3d4e5f60718293a4b5c6d7e8f90";
  },
  async cancel_macos_wechat_capture() {},
  async api_start_running_with_retry() {
    await wait(700);
    return {
      success: true,
      record_id: String(100000 + Math.floor(Math.random() * 9000)),
      retried_random_route: false,
      error_message: "",
      checkpoints: [],
    };
  },
  async api_save_running_data() {
    await wait(120);
    return true;
  },
  async api_sign_in_checkpoint() {
    await wait(350);
    return true;
  },
  async api_finish_running() {
    await wait(500);
    return true;
  },
  async get_simulation_track() {
    const bundled = await import("./simulation-route.json");
    return bundled.default as SimulationTrack;
  },
  async append_log() {},
  async clear_logs() {},
  async export_logs_to_file() {
    return isMacOS()
      ? "/Users/you/Documents/shnurunning_logs_preview.txt"
      : "C:\\Users\\you\\Documents\\shnurunning_logs_preview.txt";
  },
};

export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (isTauri()) return invoke<T>(cmd, args);
  if (mockEnabled() && mock[cmd]) return mock[cmd](args) as Promise<T>;
  throw new Error("请在桌面客户端中使用这个功能");
}

/* ---------- 自定义标题栏的窗口控制 ---------- */
async function currentWindow() {
  const mod = await import("@tauri-apps/api/window");
  return mod.getCurrentWindow();
}

export const windowControls = {
  async minimize() {
    if (isTauri()) (await currentWindow()).minimize();
  },
  async toggleMaximize() {
    if (isTauri()) (await currentWindow()).toggleMaximize();
  },
  async close() {
    if (isTauri()) (await currentWindow()).close();
  },
  async isMaximized(): Promise<boolean> {
    if (!isTauri()) return false;
    return (await currentWindow()).isMaximized();
  },
  async onResized(cb: () => void) {
    if (isTauri()) (await currentWindow()).onResized(cb);
  },
};
